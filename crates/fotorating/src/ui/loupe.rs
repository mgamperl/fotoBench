//! Bedienelemente über dem Bild in Einzelbild und Vergleich:
//! - Zoomleiste: beim Darüberfahren über die Zoomanzeige unten links erscheinen Knöpfe
//!   (Einpassen, feste Stufen, − und +). Herauszoomen geht bis unter „Einpassen“.
//! - Bewertungsleiste: beim Darüberfahren über die Sterne oben links lassen sich Sterne,
//!   Pick/Reject, „zu löschen“, Farbe und NSFW direkt setzen – über dieselben Wege wie die
//!   Tasten (`App::apply`, `set_color`, `toggle_nsfw` → Writer → XMP-Sidecar).
//!   Im Vergleich öffnet sie sich über den Sternen unter jedem Bild und gilt nur für dieses
//!   (`App::rating_bar`, gemeinsam genutzt).
//! - Rand-Navigation: ein Klick am linken/rechten Rand blättert (nur Klicks, Ziehen und
//!   Doppelklick-Zoom bleiben unberührt).
//! - Hintergrund: Rechtsklick neben das Bild wählt Dunkel, Grau oder Weiß (Einstellungen).

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, UiBuilder, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};
use fotocore::xmp::Pick;

use super::marks::{self, color_picker};
use super::{App, View, DELETE_PURPLE, GOLD, PICK_GREEN, REJECT_RED};
use crate::config::ImageBg;
use crate::style as st;

/// Kleinste Zoomstufe als Anteil von „Einpassen“.
pub(super) const MIN_OF_FIT: f32 = 0.1;
/// Größte Zoomstufe (physische Pixel je Bildpixel).
pub(super) const MAX_ZOOM: f32 = 8.0;
/// Feste Stufen für − und + (dazu kommt „Einpassen“).
const STEPS: [f32; 13] = [0.05, 0.1, 0.15, 0.25, 1.0 / 3.0, 0.5, 2.0 / 3.0, 1.0, 1.5, 2.0, 3.0, 4.0, 8.0];
/// Feste Stufen als Knöpfe in der Zoomleiste.
const QUICK: [(f32, &str); 3] = [(0.5, "50 %"), (1.0, "100 %"), (2.0, "200 %")];

/// Farbe des gewählten Bildhintergrunds.
pub(super) fn bg_color(b: ImageBg) -> Color32 {
    match b {
        ImageBg::Dark => st::IMAGE_BG,
        ImageBg::Grey => st::IMAGE_BG_GREY,
        ImageBg::White => st::IMAGE_BG_WHITE,
    }
}

/// Kleinste erlaubte Zoomstufe bei der Einpass-Stufe `fit`.
pub(super) fn min_zoom(fit: f32) -> f32 {
    (fit * MIN_OF_FIT).min(MAX_ZOOM)
}

/// Nächste Zoomstufe für + (`up`) bzw. −, ausgehend von `cur`; „Einpassen“ (`fit`) ist eine
/// Stufe. Alle Werte in physischen Pixeln je Bildpixel.
pub(super) fn zoom_step(cur: f32, fit: f32, up: bool) -> f32 {
    let lo = min_zoom(fit);
    let mut stops: Vec<f32> = STEPS.iter().copied().chain([fit, lo]).filter(|&s| s >= lo * 0.999 && s <= MAX_ZOOM).collect();
    stops.sort_by(|a, b| a.total_cmp(b));
    if up {
        stops.into_iter().find(|&s| s > cur * 1.01).unwrap_or(MAX_ZOOM)
    } else {
        stops.into_iter().rev().find(|&s| s < cur * 0.99).unwrap_or(lo)
    }
}

/// Ist die Ansicht stärker als eingepasst gezoomt (dann schwenkt Ziehen)?
pub(super) fn zoomed_in(scale: Option<f32>, fit: f32) -> bool {
    scale.is_some_and(|s| s > fit * 1.001)
}

/// Neue Zoomstufe `phys` auf `view` anwenden; nahe „Einpassen“ wird eingepasst. Aus dem
/// eingepassten Zustand heraus wird auf den Fokuspunkt gezoomt (wie mit der Leertaste).
pub(super) fn set_zoom(view: &mut View, phys: f32, fit: f32, focus: Option<(f32, f32)>) {
    if (phys - fit).abs() <= fit * 0.001 {
        *view = View::default();
        return;
    }
    if !zoomed_in(view.scale, fit) {
        view.center = focus.unwrap_or((0.5, 0.5));
    }
    view.scale = Some(phys.clamp(min_zoom(fit), MAX_ZOOM));
    view.follow_focus = false;
}

/// Wunsch aus der Zoomleiste.
pub(super) enum ZoomCmd {
    Fit,
    Set(f32),
    Step(bool),
}

/// Breite der Randzone für die Rand-Navigation.
pub(super) fn edge_width(rect: Rect) -> f32 {
    (rect.width() * 0.1).clamp(48.0, 120.0)
}

/// Richtung (-1/1), wenn `p` in einer Randzone von `rect` liegt.
pub(super) fn edge_dir(rect: Rect, p: Pos2) -> Option<i64> {
    if !rect.contains(p) {
        return None;
    }
    let w = edge_width(rect);
    if p.x < rect.left() + w {
        Some(-1)
    } else if p.x > rect.right() - w {
        Some(1)
    } else {
        None
    }
}

/// Pfeil in einer Randzone (Hinweis auf die Rand-Navigation).
pub(super) fn draw_edge_hint(painter: &egui::Painter, rect: Rect, dir: i64) {
    let w = edge_width(rect);
    let x = if dir < 0 { rect.left() + w / 2.0 } else { rect.right() - w / 2.0 };
    let c = Pos2::new(x, rect.center().y);
    painter.circle_filled(c, 20.0, st::label_bg());
    let s = 7.0 * dir as f32;
    let stroke = Stroke::new(2.5, st::TEXT);
    painter.line_segment([c + Vec2::new(-s * 0.5, -9.0), c + Vec2::new(s * 0.7, 0.0)], stroke);
    painter.line_segment([c + Vec2::new(s * 0.7, 0.0), c + Vec2::new(-s * 0.5, 9.0)], stroke);
}

/// Ist der Zeiger gerade frei (keine Taste gedrückt)? Nur dann öffnen sich Leisten beim
/// Darüberfahren, damit sie beim Ziehen/Schwenken nicht aufspringen.
fn pointer_free(ui: &egui::Ui) -> bool {
    !ui.input(|i| i.pointer.any_down())
}

/// Zoomanzeige unten links in `rect`; beim Darüberfahren eine Leiste mit Knöpfen.
/// `pct` = aktuelle Stufe in Prozent, `fit` = eingepasst.
/// `force`: immer offen (Bildschirmfotos).
pub(super) fn zoom_bar(ui: &mut egui::Ui, rect: Rect, id: egui::Id, pct: f32, fit: bool, force: bool) -> Option<ZoomCmd> {
    let open_id = id.with("zoombar");
    let open: Option<Rect> = ui.data(|d| d.get_temp(open_id)).or(force.then_some(Rect::NOTHING));
    let hover = ui.input(|i| i.pointer.hover_pos());
    // Anzeige und Leiste teilen sich eine Mittellinie und denselben linken Rand, damit die
    // Prozentzahl beim Aufklappen nicht springt.
    let h = fotocore::theme::size::CONTROL + space::XS * 2.0;
    let mid = Pos2::new(rect.left() + space::S, rect.bottom() - space::S - h / 2.0);
    let text = format!("{pct:.0} %");
    let pct_font = FontId::proportional(font::CAPTION);
    let Some(bar) = open else {
        let painter = ui.painter_at(rect);
        let chip = st::chip(&painter, mid, Align2::LEFT_CENTER, &text, st::MUTED, pct_font);
        if hover.is_some_and(|p| chip.expand(space::XS).contains(p)) && pointer_free(ui) {
            ui.data_mut(|d| d.insert_temp(open_id, chip));
            ui.ctx().request_repaint();
        }
        return None;
    };
    let mut cmd = None;
    let area = Rect::from_min_max(Pos2::new(mid.x, mid.y - h / 2.0), Pos2::new(rect.right() - space::S, mid.y + h / 2.0)).intersect(rect);
    // Mittig ausrichten (gilt auch im Rahmen): Zahl und Knöpfe auf gleicher Höhe
    let mut child = ui.new_child(UiBuilder::new().id_salt(open_id).max_rect(area).layout(Layout::left_to_right(Align::Center)));
    let resp = egui::Frame::new()
        .fill(st::label_bg())
        .corner_radius(radius::PILL)
        .inner_margin(egui::Margin::symmetric(space::S as i8, space::XS as i8))
        .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            ui.spacing_mut().button_padding = Vec2::new(space::S, 2.0);
            // reine Anzeige: nicht auswählbar, also kein Textcursor
            ui.add(egui::Label::new(RichText::new(&text).font(pct_font).color(st::TEXT)).selectable(false));
            ui.add_space(space::XS);
            let btn = |ui: &mut egui::Ui, t: &str, on: bool, tip: &str| ui.add(egui::Button::new(RichText::new(t).size(font::CAPTION)).selected(on)).on_hover_text(tip).clicked();
            if btn(ui, tr!("Einpassen"), fit, tr!("Ganzes Bild ins Fenster (Leertaste bzw. Doppelklick wechselt)")) {
                cmd = Some(ZoomCmd::Fit);
            }
            for (z, label) in QUICK {
                let on = !fit && (pct - z * 100.0).abs() < 0.5;
                if btn(ui, label, on, &tr!("{label}: ein Bildpixel auf {z} Bildschirmpixel", label, z)) {
                    cmd = Some(ZoomCmd::Set(z));
                }
            }
            if btn(ui, "−", false, tr!("Verkleinern – auch kleiner als eingepasst, mit Rand")) {
                cmd = Some(ZoomCmd::Step(false));
            }
            if btn(ui, "+", false, tr!("Vergrößern (auch Mausrad, Doppelklick, Rahmen aufziehen)")) {
                cmd = Some(ZoomCmd::Step(true));
            }
        })
        .response;
    let keep = resp.rect.union(bar).expand(space::M);
    if force || hover.is_some_and(|p| keep.contains(p)) {
        ui.data_mut(|d| d.insert_temp(open_id, resp.rect));
    } else {
        ui.data_mut(|d| d.remove::<Rect>(open_id));
        ui.ctx().request_repaint();
    }
    cmd
}

impl App {
    /// Kontextmenü neben dem Bild: Hintergrund wählen.
    pub(super) fn bg_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(180.0);
        ui.label(RichText::new(tr!("Hintergrund")).font(st::semibold(font::CAPTION + 0.5)).color(st::MUTED));
        ui.separator();
        for b in ImageBg::ALL {
            let on = self.settings.image_bg == b;
            let resp = ui
                .horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    ui.painter().rect(r, radius::SMALL, bg_color(b), Stroke::new(1.0, st::BORDER), egui::StrokeKind::Inside);
                    ui.add(egui::Button::new(b.name_de()).selected(on).frame_when_inactive(false))
                })
                .inner;
            if resp.clicked() {
                self.settings.image_bg = b;
                self.settings.save();
                ui.close();
            }
        }
        ui.separator();
        ui.label(RichText::new("Rechtsklick aufs Bild: Bewertung und Befehle").font(FontId::proportional(font::SMALL)).color(st::FAINT));
    }

    /// Bewertung oben links im Einzelbild; beim Darüberfahren die Bewertungsleiste
    /// ([`Self::rating_bar`]), die wie die Tasten auf die Auswahl wirkt.
    pub(super) fn rating_overlay(&mut self, ui: &mut egui::Ui, rect: Rect, gi: usize, tag: Option<&str>) {
        let id = ui.scope_id().with("ratebar");
        let force = self.force_overlays;
        // Offen deckt die Leiste die Pille ab; die Pille nicht darunter zeichnen (Leiste ist durchscheinend)
        let trigger = if rate_bar_open(ui, id, force) {
            Rect::NOTHING
        } else {
            let g = self.groups[gi].clone();
            super::overlay_labels(ui, rect, &g, tag)
        };
        let bounds = rect.shrink(space::M);
        self.rating_bar(ui, id, trigger, bounds.min, Align2::LEFT_TOP, bounds, gi, false, force);
    }

    /// Bewertungsleiste zum direkten Setzen von Sternen, Pick/Reject, „zu löschen“, Farbe und
    /// NSFW für Aufnahme `gi` – gemeinsam für Einzelbild und Vergleich. Sie öffnet sich, wenn der
    /// Zeiger über `trigger` (z. B. den Sternen) steht, liegt an `anchor` (Ecke `pivot`) innerhalb
    /// `bounds` und schließt, sobald der Zeiger Leiste und Auslöser verlässt.
    /// `only`: wirkt nur auf `gi` (Vergleich) statt auf die Auswahl. `force`: immer offen (Bildschirmfotos).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rating_bar(&mut self, ui: &mut egui::Ui, id: egui::Id, trigger: Rect, anchor: Pos2, pivot: Align2, bounds: Rect, gi: usize, only: bool, force: bool) {
        let hover = ui.input(|i| i.pointer.hover_pos());
        let prev: Option<Rect> = ui.data(|d| d.get_temp(id));
        if prev.is_none() && !force {
            if hover.is_some_and(|p| trigger.contains(p)) && pointer_free(ui) {
                ui.data_mut(|d| d.insert_temp(id, trigger));
                ui.ctx().request_repaint();
            }
            return;
        }
        // Eigene Ebene: liegt über Bild und Nachbarbildern, Klicks gehen nicht ans Bild darunter
        let bar = egui::Area::new(id.with("area"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor)
            .pivot(pivot)
            .constrain_to(bounds)
            .show(ui.ctx(), |ui| {
                ui.set_max_width(bounds.width());
                egui::Frame::new()
                    // deckend: liegt im Vergleich über der Zoomanzeige
                    .fill(st::label_bg().to_opaque())
                    .corner_radius(radius::PILL)
                    .inner_margin(egui::Margin::symmetric(space::M as i8, space::XS as i8))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if only {
                                self.rate_one(gi, |app| app.rating_bar_ui(ui, gi));
                            } else {
                                self.rating_bar_ui(ui, gi);
                            }
                        });
                    });
            })
            .response
            .rect;
        let keep = bar.union(trigger).union(prev.unwrap_or(bar)).expand(space::M);
        if force || hover.is_some_and(|p| keep.contains(p)) {
            ui.data_mut(|d| d.insert_temp(id, bar));
        } else {
            ui.data_mut(|d| d.remove::<Rect>(id));
            ui.ctx().request_repaint();
        }
    }

    /// Inhalt der Bewertungsleiste: Sterne (Vorschau beim Darüberfahren), Markierungen, Farben.
    fn rating_bar_ui(&mut self, ui: &mut egui::Ui, gi: usize) {
        let g = &self.groups[gi];
        let (rating, pick, del, color, nsfw) = (g.labels.rating, g.labels.pick, g.labels.to_delete, g.color, g.nsfw());
        ui.spacing_mut().item_spacing.x = space::XS;
        // Sterne: Vorschau beim Darüberfahren, Klick auf die gesetzte Zahl entfernt sie
        let star_font = st::semibold(font::OVERLAY);
        let mut rects = Vec::new();
        let mut resps = Vec::new();
        for k in 1..=5u8 {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(24.0, 30.0), Sense::click());
            let tip = if k == rating {
                trn!(k, "{n} Stern – Klick entfernt die Sterne (Taste 0)", "{n} Sterne – Klick entfernt die Sterne (Taste 0)")
            } else {
                trn!(k, "{n} Stern (Taste {n})", "{n} Sterne (Taste {n})")
            };
            resps.push(resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand));
            rects.push(r);
        }
        let hot = resps.iter().position(|r| r.hovered()).map(|i| i as u8 + 1);
        let shown = hot.unwrap_or(rating);
        for (i, r) in rects.iter().enumerate() {
            let k = i as u8 + 1;
            let (ch, c) = if k <= shown { ('★', if hot.is_some() { GOLD.gamma_multiply(0.85) } else { GOLD }) } else { ('☆', st::FAINT) };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, ch, star_font.clone(), c);
        }
        if let Some(k) = resps.iter().position(|r| r.clicked()).map(|i| i as u8 + 1) {
            self.set_rating(if k == rating { 0 } else { k });
        }
        ui.add_space(space::S);
        let flag = |ui: &mut egui::Ui, t: &str, c: Color32, on: bool, tip: &str| {
            let text = RichText::new(t).font(st::semibold(font::BODY)).color(if on { c } else { st::MUTED });
            ui.add(egui::Button::new(text).selected(on)).on_hover_text(tip).clicked()
        };
        if flag(ui, "✔ Pick", PICK_GREEN, pick == Pick::Accepted, tr!("Ausgewählt (Taste P) – nochmal klicken hebt auf")) {
            self.toggle_pick(Pick::Accepted);
        }
        if flag(ui, "✖ Reject", REJECT_RED, pick == Pick::Rejected, tr!("Abgelehnt (Taste X) – nochmal klicken hebt auf")) {
            self.toggle_pick(Pick::Rejected);
        }
        if flag(ui, tr!("🗑 löschen"), DELETE_PURPLE, del, tr!("Zum Löschen vormerken (Taste D) – gelöscht wird erst über „Vorgemerkte löschen“, mit Rückfrage")) {
            self.toggle_delete();
        }
        if self.settings.nsfw_controls && flag(ui, "NSFW", marks::NSFW_COLOR, nsfw, tr!("Als NSFW markieren (Stichwort „nsfw“) – mit Ansicht → „NSFW ausblenden“ überall ausgeblendet")) {
            self.toggle_nsfw();
        }
        ui.add_space(space::S);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if let Some(c) = color_picker(ui, Some(color), tr!("Farbe entfernen"), true) {
                // Klick auf die gesetzte Farbe entfernt sie (set_color schaltet um)
                self.set_color(c);
            }
        });
    }
}

/// Ist die Bewertungsleiste `id` gerade offen?
pub(super) fn rate_bar_open(ui: &egui::Ui, id: egui::Id, force: bool) -> bool {
    force || ui.data(|d| d.get_temp::<Rect>(id)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_include_fit_and_go_below_it() {
        let fit = 0.4;
        // vom Einpassen aus: kleiner als eingepasst ist erlaubt
        assert_eq!(zoom_step(fit, fit, false), 1.0 / 3.0);
        assert_eq!(zoom_step(fit, fit, true), 0.5);
        // „Einpassen“ ist eine Stufe
        assert_eq!(zoom_step(1.0 / 3.0, fit, true), fit);
        assert_eq!(zoom_step(0.5, fit, false), fit);
        // untere und obere Grenze
        assert_eq!(zoom_step(min_zoom(fit), fit, false), min_zoom(fit));
        assert_eq!(zoom_step(MAX_ZOOM, fit, true), MAX_ZOOM);
        assert!((min_zoom(fit) - 0.04).abs() < 1e-6);
    }

    #[test]
    fn set_zoom_snaps_to_fit_and_clamps() {
        let mut v = View::default();
        set_zoom(&mut v, 0.2, 0.4, Some((0.3, 0.7)));
        assert_eq!(v.scale, Some(0.2));
        assert_eq!(v.center, (0.3, 0.7));
        set_zoom(&mut v, 0.4, 0.4, None);
        assert_eq!(v.scale, None);
        set_zoom(&mut v, 0.001, 0.4, None);
        assert_eq!(v.scale, Some(min_zoom(0.4)));
    }

    #[test]
    fn edges() {
        let r = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0));
        assert_eq!(edge_dir(r, Pos2::new(10.0, 300.0)), Some(-1));
        assert_eq!(edge_dir(r, Pos2::new(995.0, 300.0)), Some(1));
        assert_eq!(edge_dir(r, Pos2::new(500.0, 300.0)), None);
        assert_eq!(edge_dir(r, Pos2::new(-5.0, 300.0)), None);
    }
}
