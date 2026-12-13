//! Galerie-Raster: sichtbare Zeilen zeichnen (siehe [`super::grid_layout`]), Kacheln mit
//! Bewertung, Trennzeilen nach Datum und Auswahlrahmen beim Ziehen.
//!
//! Auf der Kachel lassen sich Sterne (Klick auf die Sternreihe) und die Farbe (Klick auf den
//! Farbpunkt öffnet eine Auswahl) direkt setzen – nur für dieses Foto, ohne die Auswahl zu
//! ändern. Die Schärfe steht als kleiner Balken neben den Markierungen, die Zahl im Tooltip.

use std::collections::HashSet;

use eframe::egui::{self, Align2, Color32, FontId, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};
use fotocore::xmp::{ColorLabel, Pick};

use crate::loader::Level;
use crate::config::Dividers;
use crate::style as st;

use super::marks::{self, color_picker};
use super::grid_layout;
/// Höchstens so viele Miniaturen rund um den sichtbaren Bereich vorladen (mit den sichtbaren).
/// Zusammen mit denen rund um das aktuelle Foto muss das unter der Grenze des Textur-Caches
/// bleiben (600, beim Verdrängen bleiben 540), sonst werden Miniaturen ständig verdrängt und neu
/// geladen.
const PREFETCH_THUMBS: usize = 240;

use super::{App, Mode, Marquee, GOLD, PICK_GREEN, REJECT_RED, DELETE_PURPLE, short_err, fit_rect};

impl App {
    /// Auswahlrahmen: Ziehen in der Galerie wählt alle berührten Fotos aus (mit Strg/Umschalt
    /// zusätzlich zur bisherigen Auswahl); am oberen/unteren Rand wird mitgescrollt.
    pub(super) fn grid_marquee(&mut self, ui: &egui::Ui, inner: Rect, origin: egui::Pos2) {
        let (pressed, down, pos, mods) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos(), i.modifiers));
        let Some(p) = pos else { return };
        if pressed {
            // nur direkt in der Galerie (nicht auf der Scrollleiste, nicht in Menüs darüber)
            let ours = ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id());
            if inner.contains(p) && p.x < inner.right() - 14.0 && ours {
                // Auf einem ausgewählten Foto beginnt Ziehen zum Verschieben, sonst der Rahmen
                if !(mods.command || mods.shift) && self.grid_layout.pos_at((p - origin).to_pos2()).and_then(|i| self.view.get(i)).is_some_and(|gi| self.selected.contains(gi)) {
                    self.start_photo_drag(p);
                    return;
                }
                let base = if mods.command || mods.shift { self.selected.clone() } else { HashSet::new() };
                self.marquee = Some(Marquee { start: (p - origin).to_pos2(), base, active: false });
            }
            return;
        }
        let Some(m) = &mut self.marquee else { return };
        if !down {
            self.marquee = None;
            self.grid_autoscroll = 0.0;
            return;
        }
        let now = (p - origin).to_pos2();
        if !m.active && (now - m.start).length() < 6.0 {
            return;
        }
        m.active = true;
        let area = Rect::from_two_pos(m.start, now);
        let mut sel = m.base.clone();
        let hits = self.grid_layout.hits(area);
        for &pos in &hits {
            if let Some(&gi) = self.view.get(pos) {
                sel.insert(gi);
            }
        }
        let start = m.start;
        self.selected = sel;
        if let (Some(&first), Some(&last)) = (hits.first(), hits.last()) {
            self.cur = last;
            self.anchor = Some(first);
        }
        // Rahmen zeichnen
        let screen = Rect::from_two_pos(start + origin.to_vec2(), p).intersect(inner);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("grid-marquee")));
        painter.rect_filled(screen, 2.0, st::accent_alpha(28));
        painter.rect_stroke(screen, 2.0, Stroke::new(1.0, st::ACCENT), StrokeKind::Inside);
        // am Rand mitscrollen
        let edge = 28.0;
        self.grid_autoscroll = if p.y < inner.top() + edge {
            -(inner.top() + edge - p.y).min(edge) * 0.8
        } else if p.y > inner.bottom() - edge {
            (p.y - (inner.bottom() - edge)).min(edge) * 0.8
        } else {
            0.0
        };
        ui.ctx().request_repaint();
    }

    /// Gruppe (Index in `groups`) und Abstand zur Oberkante des Fotos, das bei einer Änderung
    /// der Ansicht an seiner Bildschirmstelle bleiben soll (siehe `GridLayout::anchor`).
    pub(super) fn scroll_anchor(&self) -> Option<(usize, f32)> {
        if self.grid_layout.len != self.view.len() {
            return None;
        }
        let (off, vh) = self.grid_scroll;
        let (pos, dy) = self.grid_layout.anchor(self.cur, off, vh)?;
        Some((*self.view.get(pos)?, dy))
    }

    pub(super) fn ui_grid(&mut self, ui: &mut egui::Ui) {
        let size = self.settings.thumb_size;
        let cell = Vec2::new(size + 12.0, size + 50.0);
        let gap = ui.spacing().item_spacing;
        let cols = (((ui.available_width() + gap.x) / (cell.x + gap.x)).floor() as usize).max(1);
        self.grid_cols = cols;
        // Zeilen samt Trennzeilen (Aufnahmedatum in Sortierreihenfolge)
        let header_h = font::BODY + 2.0 * space::M;
        let (groups, view, folded) = (&self.groups, &self.view, &self.folded);
        // nach Unterordnern gegliedert: Trennzeilen je Ordner statt nach Datum
        let mode = if self.subfolder_view { Dividers::Folder } else { self.settings.dividers };
        let key = grid_layout::LayoutKey { view_gen: self.view_gen, len: view.len(), cols, cell, gap, header_h, mode, collapse_gen: self.folded_gen };
        self.grid_cache.ensure(&mut self.grid_layout, key, || {
            grid_layout::GridLayout::build(view.len(), cols, cell, gap, header_h, mode, folded, |p| {
                let g = &groups[view[p]];
                if mode == Dividers::Folder { g.folder.to_str().unwrap_or("") } else { g.taken.as_str() }
            })
        });
        // Tastatur/Sprung in einen eingeklappten Abschnitt: diesen wieder aufklappen
        if self.scroll_to_cur
            && let Some(k) = self.grid_layout.folded_header(self.cur).map(|r| r.key.clone())
        {
            self.folded.remove(&k);
            self.folded_gen += 1;
            ui.ctx().request_repaint();
            return;
        }
        let base = match &self.source {
            Some(crate::db::Source::Folder(p)) if mode == Dividers::Folder => Some(p.clone()),
            _ => None,
        };
        let mut area = egui::ScrollArea::vertical()
            .id_salt("grid")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::Never, ..Default::default() });
        if self.marquee.as_ref().is_some_and(|m| m.active) && self.grid_autoscroll != 0.0 {
            area = area.vertical_scroll_offset((self.grid_scroll.0 + self.grid_autoscroll).max(0.0));
        }
        if self.scroll_to_cur {
            self.scroll_to_cur = false;
            self.grid_anchor = None;
            if let Some(r) = self.grid_layout.reveal_rect(self.cur) {
                let (off, vh) = self.grid_scroll;
                if r.top() < off {
                    area = area.vertical_scroll_offset(r.top());
                } else if r.bottom() > off + vh && vh > 0.0 {
                    area = area.vertical_scroll_offset(r.bottom() - vh);
                }
            }
        } else if let Some((pos, dy)) = self.grid_anchor.take()
            && let Some(off) = self.grid_layout.anchored_offset(pos, dy)
        {
            // Ansicht hat sich geändert (z. B. Abgleich im Hintergrund): Stelle halten
            area = area.vertical_scroll_offset(off);
        }
        let mut clicked: Option<(usize, Modifiers, bool)> = None;
        // Klick auf die Sternreihe einer Kachel: (Aufnahme, Sterne)
        let mut star_click: Option<(usize, u8)> = None;
        let mut menu_on: Option<usize> = None;
        let mut section_click: Option<std::ops::Range<usize>> = None;
        // Klick auf den Pfeil einer Trennzeile: (Schlüssel, nur dieser / alle)
        let mut fold_click: Option<(String, bool)> = None;
        let mut fold_all: Option<bool> = None;
        let mut origin = egui::Pos2::ZERO;
        let layout = std::mem::take(&mut self.grid_layout);
        let cur_row = layout.row_of(self.cur).unwrap_or(0);
        let out = area.show_viewport(ui, |ui, viewport| {
            // Inhalts-Ursprung (berücksichtigt Scrollen); gezeichnet werden nur sichtbare Zeilen
            origin = ui.max_rect().min;
            ui.set_min_size(Vec2::new(ui.available_width(), layout.height));
            for ri in layout.rows_in(viewport.top(), viewport.bottom()) {
                let row = &layout.rows[ri];
                if let Some((title, n)) = &row.header {
                    let rect = Rect::from_min_size(origin + Vec2::new(0.0, row.y), Vec2::new(ui.max_rect().width(), row.h));
                    // links der Pfeil zum Ein-/Ausklappen, der Rest wählt den Abschnitt aus
                    let arrow = Rect::from_min_size(rect.min, Vec2::new(rect.height(), rect.height()));
                    let fold = ui
                        .interact(arrow, ui.scope_id().with(("grid-fold", row.start)), Sense::click())
                        .on_hover_text(if row.collapsed { tr!("Aufklappen (Strg+Klick: alle)") } else { tr!("Einklappen (Strg+Klick: alle)") });
                    if fold.clicked() {
                        fold_click = Some((row.key.clone(), ui.input(|i| i.modifiers.command)));
                    }
                    let rest = Rect::from_min_max(egui::pos2(arrow.right(), rect.top()), rect.max);
                    let resp = ui
                        .interact(rest, ui.scope_id().with(("grid-header", row.start)), Sense::click())
                        .on_hover_text(trn!(
                            *n,
                            "{n} Foto – Klick wählt alle Fotos dieses Abschnitts aus.\nTrenner umstellen: Menü Ansicht → Trenner",
                            "{n} Fotos – Klick wählt alle Fotos dieses Abschnitts aus.\nTrenner umstellen: Menü Ansicht → Trenner"
                        ));
                    if resp.clicked() {
                        section_click = Some(layout.section(ri));
                    }
                    resp.context_menu(|ui| {
                        if ui.button(tr!("Alle Abschnitte einklappen")).clicked() {
                            fold_all = Some(true);
                            ui.close();
                        }
                        if ui.button(tr!("Alle Abschnitte aufklappen")).clicked() {
                            fold_all = Some(false);
                            ui.close();
                        }
                    });
                    // Ordner relativ zum geöffneten Ordner („06\\20260601_Urlaub“)
                    let shown = match &base {
                        Some(b) => std::path::Path::new(title)
                            .strip_prefix(b)
                            .ok()
                            .filter(|r| !r.as_os_str().is_empty())
                            .map_or_else(|| b.file_name().map_or_else(|| title.clone(), |n| n.to_string_lossy().to_string()), |r| r.display().to_string()),
                        None => title.clone(),
                    };
                    draw_divider(ui, rect, &shown, *n, resp.hovered(), row.collapsed, fold.hovered());
                    continue;
                }
                for pos in row.start..row.end {
                    let gi = self.view[pos];
                    let Some(r) = layout.cell_rect(pos) else { continue };
                    let rect = r.translate(origin.to_vec2());
                    let resp = ui.interact(rect, ui.scope_id().with(("grid-cell", pos)), Sense::click());
                    let stars = if ui.is_rect_visible(rect) { self.draw_cell(ui, rect, pos, gi, ri.abs_diff(cur_row)) } else { Rect::NOTHING };
                    // Sternreihe gehört zur Kachel (Rechtsklick, Ziehen bleiben gleich); nur der
                    // einfache Klick setzt Sterne, ein Doppelklick dort öffnet nichts
                    let resp = match star_at(stars, ui.input(|i| i.pointer.hover_pos())) {
                        Some(k) => resp.on_hover_text(star_tip(k, self.groups[gi].labels.rating)),
                        None => resp,
                    };
                    let on_star = star_at(stars, ui.input(|i| i.pointer.interact_pos()));
                    if let Some(k) = on_star.filter(|_| resp.clicked() || resp.double_clicked()) {
                        if !resp.double_clicked() {
                            star_click = Some((gi, k));
                        }
                    } else if resp.double_clicked() {
                        clicked = Some((pos, Modifiers::NONE, true));
                    } else if resp.clicked() {
                        clicked = Some((pos, ui.input(|i| i.modifiers), false));
                    } else if resp.secondary_clicked() {
                        // Rechtsklick: Foto in der Auswahl -> Auswahl behalten, sonst nur dieses auswählen
                        if self.selected.contains(&gi) {
                            menu_on = Some(pos);
                        } else {
                            clicked = Some((pos, Modifiers::NONE, false));
                        }
                    }
                    resp.context_menu(|ui| self.photo_menu(ui));
                }
            }
        });
        if let Some((key, all)) = fold_click {
            let close = !self.folded.contains(&key);
            fold_all = if all { Some(close) } else { None };
            if !all {
                if close {
                    self.folded.insert(key);
                } else {
                    self.folded.remove(&key);
                }
                self.folded_gen += 1;
            }
        }
        if let Some(close) = fold_all {
            if close {
                self.folded.extend(layout.rows.iter().filter(|r| r.header.is_some()).map(|r| r.key.clone()));
            } else {
                self.folded.clear();
            }
            self.folded_gen += 1;
        }
        self.grid_layout = layout;
        self.grid_scroll = (out.state.clamped_offset().y, out.inner_rect.height());
        self.prefetch_grid_rows();
        self.grid_marquee(ui, out.inner_rect, origin);
        if self.marquee.as_ref().is_some_and(|m| m.active) || self.photo_drag_active() {
            // Klicks während des Ziehens nicht als Auswahl werten
            clicked = None;
            menu_on = None;
            section_click = None;
            star_click = None;
        }
        if let Some((gi, k)) = star_click {
            // Klick auf die gesetzte Zahl entfernt die Sterne (wie in der Bewertungsleiste)
            let n = if self.groups[gi].labels.rating == k { 0 } else { k };
            self.rate_one(gi, |app| app.set_rating(n));
        }
        if let Some(pos) = menu_on {
            self.cur = pos;
        }
        if let Some(range) = section_click.filter(|r| !r.is_empty()) {
            // Trennzeile angeklickt: alle Fotos des Abschnitts auswählen
            self.set_cur(range.start, false, false);
            self.selected = range.clone().filter_map(|p| self.view.get(p).copied()).collect();
            self.anchor = Some(range.start);
            self.scroll_to_cur = false;
        }
        if let Some((pos, m, double)) = clicked {
            self.set_cur(pos, m.command, m.shift);
            self.scroll_to_cur = false;
            if double {
                self.mode = Mode::Loupe;
            }
        }
    }

    /// Miniaturen eine Bildschirmhöhe über und unter dem sichtbaren Bereich vorladen, damit
    /// sie beim Scrollen schon da sind (unabhängig vom aktuellen Foto; die sichtbaren Kacheln
    /// fordern ihre eigenen mit höherem Vorrang an).
    fn prefetch_grid_rows(&mut self) {
        let (off, vh) = self.grid_scroll;
        if vh <= 0.0 || self.grid_layout.len != self.view.len() {
            return;
        }
        let mut want = Vec::new();
        for (pos, dist) in grid_layout::prefetch(&self.grid_layout, off, vh, PREFETCH_THUMBS) {
            if let Some(p) = self.view.get(pos).and_then(|&gi| self.groups[gi].display(self.raw_mode)) {
                want.push((p.to_path_buf(), 200 - (dist / vh.max(1.0) * 100.0) as i64));
            }
        }
        for (p, prio) in want {
            self.want_image(&p, Level::Thumb, prio);
        }
    }

    /// Zeichnet eine Kachel. `row_dist` = Abstand in Zeilen zum aktuellen Bild (Ladevorrang).
    /// Gibt die Fläche der Sternreihe zurück (Klick dort setzt Sterne, siehe `ui_grid`).
    fn draw_cell(&mut self, ui: &mut egui::Ui, rect: Rect, pos: usize, gi: usize, row_dist: usize) -> Rect {
        let is_cur = pos == self.cur;
        let is_sel = self.selected.contains(&gi);
        let hovered = ui.rect_contains_pointer(rect);
        let painter = ui.painter_at(rect);
        let card = rect.shrink(3.0);
        // Farbmarkierung: Kachel leicht in der Farbe getönt (Auswahl liegt darüber)
        let color = self.groups[gi].color;
        let bg = if is_sel && color == ColorLabel::None {
            st::accent_alpha(34)
        } else if color != ColorLabel::None {
            st::label_tint(color.rgb(), hovered && !is_sel)
        } else if hovered {
            st::SURFACE_HOVER
        } else {
            st::SURFACE
        };
        painter.rect_filled(card, radius::MEDIUM, bg);
        if is_sel && color != ColorLabel::None {
            painter.rect_filled(card, radius::MEDIUM, st::accent_alpha(34));
        }
        if is_cur {
            painter.rect_stroke(card, radius::MEDIUM, Stroke::new(2.0, st::ACCENT), StrokeKind::Inside);
        } else if is_sel {
            painter.rect_stroke(card, radius::MEDIUM, Stroke::new(1.0, st::accent_alpha(110)), StrokeKind::Inside);
        }
        let g = self.groups[gi].clone();
        let img_area = Rect::from_min_size(rect.min + Vec2::new(9.0, 9.0), Vec2::new(self.settings.thumb_size - 6.0, self.settings.thumb_size - 6.0));
        let dim = g.labels.pick == Pick::Rejected || g.labels.to_delete;
        if let Some(path) = g.display(self.raw_mode) {
            let prio = 500 - (row_dist as i64).min(400);
            self.want_image(path, Level::Thumb, prio);
            if let Some((tex, _)) = self.tex.best(path, Level::Screen) {
                let r = fit_rect(img_area, tex.resolution_vec2());
                let tint = if dim { Color32::from_gray(80) } else { Color32::WHITE };
                painter.add(egui::epaint::RectShape::filled(r, radius::SMALL, tint).with_texture(tex.id(), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))));
                if g.video() == Some(path) {
                    self.video_badge(&painter, path, r, prio);
                }

            } else if let Some(err) = self.tex.failed.get(&(path.to_path_buf(), Level::Thumb)) {
                painter.text(img_area.center(), Align2::CENTER_CENTER, short_err(err), FontId::proportional(font::SMALL), st::MUTED);
            } else {
                painter.rect_filled(img_area.shrink(img_area.width() * 0.08), radius::SMALL, st::CANVAS);
            }
        } else {
            painter.text(img_area.center(), Align2::CENTER_CENTER, format!("{}\nkeine Vorschau", g.kinds_label()), FontId::proportional(font::SMALL), st::MUTED);
        }
        // Beschriftung
        let y = img_area.bottom() + 7.0;
        let x = card.left() + 8.0;
        // Sterne einzeln, damit die Reihe beim Darüberfahren die Bewertung vorschaut
        let star_font = FontId::proportional(15.0);
        let sw = painter.layout_no_wrap("★".into(), star_font.clone(), GOLD).size();
        let stars = Rect::from_min_size(Pos2::new(x, y), Vec2::new(sw.x * 5.0, sw.y)).expand2(Vec2::new(0.0, 2.0));
        let free = !ui.input(|i| i.pointer.any_down());
        let hot = if self.force_overlays && is_cur { Some(4) } else { star_at(stars, ui.input(|i| i.pointer.hover_pos())).filter(|_| free) };
        let shown = hot.unwrap_or(g.labels.rating);
        for i in 0..5u8 {
            let (ch, c) = if i < shown { ("★", if hot.is_some() { GOLD.gamma_multiply(0.85) } else { GOLD }) } else { ("☆", st::FAINT) };
            painter.text(Pos2::new(x + sw.x * i as f32, y), Align2::LEFT_TOP, ch, star_font.clone(), c);
        }
        let mut rx = card.right() - 8.0;
        // Farbpunkt ganz rechts: Klick öffnet die Farbauswahl (ohne Farbe beim Darüberfahren als Kreis)
        let r = 6.0;
        let dot_c = Pos2::new(rx - r, y + 9.0);
        let dresp = ui.interact(Rect::from_center_size(dot_c, Vec2::splat(2.0 * r + space::S)), ui.scope_id().with(("grid-color", pos)), Sense::click());
        let force_open = self.force_overlays && is_cur;
        let open = force_open || egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&dresp));
        if g.color != ColorLabel::None {
            marks::dot(&painter, dot_c, r, g.color);
        } else if hovered || open {
            painter.circle_stroke(dot_c, r - 0.5, Stroke::new(1.0, st::FAINT));
        }
        if dresp.hovered() || open {
            painter.circle_stroke(dot_c, r + 2.0, Stroke::new(1.0, st::MUTED));
        }
        rx -= 2.0 * r + 7.0;
        let dresp = dresp
            .on_hover_text(if g.color == ColorLabel::None { tr!("Farbmarkierung setzen (Tasten 6–9)") } else { tr!("Farbmarkierung ändern oder entfernen (Tasten 6–9)") })
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        egui::Popup::menu(&dresp).open_memory(force_open.then_some(egui::SetOpenCommand::Bool(true))).show(|ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if let Some(c) = color_picker(ui, Some(g.color), tr!("Farbe entfernen"), true) {
                    // nur dieses Foto; Klick auf die gesetzte Farbe entfernt sie
                    self.rate_one(gi, |app| app.set_color(c));
                    ui.close();
                }
            });
        });
        let mut badge = |text: &str, color: Color32| {
            let r = painter.text(Pos2::new(rx, y), Align2::RIGHT_TOP, text, FontId::proportional(15.0), color);
            rx = r.left() - 7.0;
        };
        match g.labels.pick {
            Pick::Accepted => badge("✔", PICK_GREEN),
            Pick::Rejected => badge("✖", REJECT_RED),
            Pick::Pending => badge("?", st::MUTED),
            Pick::None => {}
        }
        if g.labels.to_delete {
            badge("🗑", DELETE_PURPLE);
        }
        if g.nsfw() {
            badge("NSFW", marks::NSFW_COLOR);
        }
        // Gesichter ohne Namen (Ansicht → „Unbekannte Gesichter markieren“)
        if self.settings.show_unnamed
            && let Some(&n) = self.unnamed.get(&(g.folder.to_string_lossy().to_lowercase(), g.stem.to_lowercase()))
        {
            let chip = unnamed_badge(&painter, Pos2::new(rx, y), n);
            ui.interact(chip, ui.scope_id().with(("unnamed", gi)), Sense::hover())
                .on_hover_text(trn!(n as usize, "{n} Gesicht ohne Namen", "{n} Gesichter ohne Namen"));
            rx = chip.left() - 7.0;
        }
        // Qualität als dezenter Balken (Länge = Gesamtwert), Serienrang davor, Begründung im Tooltip
        self.quality_badge(ui, &painter, rx, y, gi, pos);
        // Name, bei Platzmangel ohne Dateitypen und abgeschnitten
        let name_color = if is_cur { st::TEXT } else { st::MUTED };
        let max_w = card.width() - 16.0;
        let full = painter.layout_no_wrap(format!("{}  ·  {}", g.stem, g.kinds_label()), FontId::proportional(font::SMALL), name_color);
        let galley = if full.size().x <= max_w { full } else { painter.layout_no_wrap(g.stem.clone(), FontId::proportional(font::SMALL), name_color) };
        ui.painter_at(card.shrink2(Vec2::new(6.0, 1.0))).galley(Pos2::new(x, y + 21.0), galley, name_color);
        stars
    }
}

/// Stern (1–5) unter `p`, wenn `p` auf der Sternreihe `stars` liegt.
fn star_at(stars: Rect, p: Option<Pos2>) -> Option<u8> {
    let p = p.filter(|p| stars.is_positive() && stars.contains(*p))?;
    Some((((p.x - stars.left()) / stars.width() * 5.0).floor() as i32 + 1).clamp(1, 5) as u8)
}

/// Tooltip über Stern `k` einer Kachel mit Bewertung `rating`.
fn star_tip(k: u8, rating: u8) -> String {
    let n = trn!(k, "{n} Stern", "{n} Sterne");
    if k == rating { tr!("{n} – Klick entfernt die Sterne (nur dieses Foto)", n) } else { tr!("Klick: {n} für dieses Foto (Taste {k} wirkt auf die Auswahl)", n, k) }
}

/// Trennzeile der Galerie: Datum, Zahl der Fotos und eine feine Linie bis zum Rand.
fn draw_divider(ui: &egui::Ui, rect: Rect, title: &str, n: usize, hovered: bool, collapsed: bool, arrow_hovered: bool) {
    let painter = ui.painter_at(rect);
    // Pfeil gezeichnet (nicht jede Schrift hat ▸/▾): rechts = eingeklappt, unten = offen
    let c = Pos2::new(rect.left() + rect.height() / 2.0, rect.center().y + space::XS / 2.0);
    let s = 4.5;
    let pts = if collapsed {
        vec![c + Vec2::new(-s * 0.6, -s), c + Vec2::new(s * 0.9, 0.0), c + Vec2::new(-s * 0.6, s)]
    } else {
        vec![c + Vec2::new(-s, -s * 0.6), c + Vec2::new(s, -s * 0.6), c + Vec2::new(0.0, s * 0.9)]
    };
    painter.add(egui::Shape::convex_polygon(pts, if arrow_hovered { st::ACCENT } else { st::MUTED }, Stroke::NONE));
    let x = rect.left() + rect.height();
    let y = rect.center().y + space::XS / 2.0;
    let t = painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, title, st::semibold(font::BODY), if hovered { st::ACCENT } else { st::TEXT });
    let c = painter.text(Pos2::new(t.right() + space::S, y), Align2::LEFT_CENTER, n.to_string(), FontId::proportional(font::SMALL), st::FAINT);
    let lx = c.right() + space::M;
    if lx < rect.right() - space::S {
        painter.hline(lx..=rect.right() - space::S, y, Stroke::new(1.0, st::BORDER));
    }
}

/// Hinweis, wenn nichts anzuzeigen ist.
pub(super) fn empty_hint(ui: &egui::Ui, rect: Rect, no_source: bool) {
    let p = ui.painter_at(rect);
    let c = rect.center();
    let (title, sub) = if no_source {
        (tr!("Keine Fotos"), tr!("Links einen Import oder Ordner wählen – oder mit „+ Ordner“ einen Ordner aufnehmen."))
    } else {
        (tr!("Keine Bilder für diesen Filter"), tr!("Filter oben auf „Alle“ stellen bzw. die Suche zurücksetzen."))
    };
    p.text(c - Vec2::new(0.0, 14.0), Align2::CENTER_CENTER, title, st::semibold(font::TITLE), st::MUTED);
    p.text(c + Vec2::new(0.0, 16.0), Align2::CENTER_CENTER, sub, FontId::proportional(font::BODY), st::FAINT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_hit() {
        let r = Rect::from_min_size(Pos2::new(10.0, 0.0), Vec2::new(50.0, 10.0));
        assert_eq!(star_at(r, Some(Pos2::new(11.0, 5.0))), Some(1));
        assert_eq!(star_at(r, Some(Pos2::new(35.0, 5.0))), Some(3));
        assert_eq!(star_at(r, Some(Pos2::new(60.0, 5.0))), Some(5));
        assert_eq!(star_at(r, Some(Pos2::new(5.0, 5.0))), None);
        assert_eq!(star_at(r, None), None);
        assert_eq!(star_at(Rect::NOTHING, Some(Pos2::new(11.0, 5.0))), None);
    }
}

/// Marke in der Symbolzeile (rechtsbündig an `right_top`): Kopf-Symbol und so viele Gesichter
/// ohne Namen. Gibt den belegten Bereich zurück.
fn unnamed_badge(painter: &egui::Painter, right_top: Pos2, n: u32) -> Rect {
    let font = FontId::proportional(font::SMALL);
    let text = painter.layout_no_wrap(n.to_string(), font, st::WARNING);
    let h = 18.0;
    let icon = 12.0;
    let w = icon + 3.0 + text.size().x;
    let rect = Rect::from_min_size(Pos2::new(right_top.x - w, right_top.y), Vec2::new(w, h));
    // Kopf und Schultern gezeichnet (nicht jede Schrift hat ein Personen-Symbol)
    let ic = Pos2::new(rect.left() + icon / 2.0, rect.center().y);
    painter.circle_filled(ic + Vec2::new(0.0, -2.5), 2.8, st::WARNING);
    let shoulders = Rect::from_center_size(ic + Vec2::new(0.0, 4.0), Vec2::new(icon * 0.85, 5.0));
    painter.rect_filled(shoulders, egui::CornerRadius { nw: 4, ne: 4, sw: 1, se: 1 }, st::WARNING);
    painter.galley(Pos2::new(rect.left() + icon + 3.0, rect.center().y - text.size().y / 2.0), text, st::WARNING);
    rect
}
