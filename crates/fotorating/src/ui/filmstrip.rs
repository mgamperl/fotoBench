//! Filmstreifen: Leiste mit Miniaturen unter Einzelbild und Vergleich.
//!
//! Das aktuelle Bild steht in der Mitte, links und rechts die vorigen und nächsten der
//! Reihenfolge. Ausgewählte und verglichene Bilder sind markiert. Das Mausrad über der Leiste
//! blättert sie zur Seite, ohne das Bild zu wechseln; ein Wechsel des aktuellen Bildes
//! zentriert sie wieder. Klick springt zum Bild (Einzelbild) bzw. tauscht es in den Vergleich.

use eframe::egui::{self, Color32, FontId, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::tr;
use fotocore::xmp::{ColorLabel, Pick};

use crate::loader::Level;
use crate::style as st;

use super::marks;
use super::nav::MAX_COMPARE;
use super::{App, Mode, View, GOLD, fit_rect};

/// Seitenverhältnis einer Zelle (Breite zu Höhe): die meisten Fotos sind 3:2 quer.
const CELL_ASPECT: f32 = 1.5;

impl App {
    pub(super) fn ui_filmstrip(&mut self, ui: &mut egui::Ui) {
        // Ganze Fläche belegen, sonst schrumpft das Panel auf seine Mindesthöhe
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let n = self.view.len();
        if n == 0 || rect.height() < 8.0 {
            return;
        }
        let gap = space::XS;
        let cell_h = rect.height();
        let cell_w = (cell_h * CELL_ASPECT).round();
        let step = cell_w + gap;
        // Neues aktuelles Bild: Leiste wieder darauf zentrieren
        if self.strip.cur != self.cur {
            self.strip.cur = self.cur;
            self.strip.shift = 0.0;
        }
        // Mausrad überall über der Leiste, auch über den Miniaturen: die sind anklickbar und
        // verdecken für egui das `hovered` der darunterliegenden Fläche
        if ui.rect_contains_pointer(rect) && ui.ctx().dragged_id().is_none() {
            let d = ui.input(|i| i.smooth_scroll_delta);
            let delta = if d.x.abs() > d.y.abs() { d.x } else { d.y };
            if delta != 0.0 {
                self.strip.shift -= delta / step;
                // nicht zusätzlich das Bild darüber zoomen lassen
                ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
        }
        let cur = self.cur as f32;
        self.strip.shift = self.strip.shift.clamp(-cur, (n - 1) as f32 - cur);
        let center = cur + self.strip.shift;

        let half = (rect.width() / 2.0 / step).ceil() as i64 + 1;
        let first = (center.round() as i64 - half).max(0) as usize;
        let last = ((center.round() as i64 + half) as usize).min(n - 1);
        let painter = ui.painter_at(rect);
        let mut clicked: Option<(usize, Modifiers)> = None;
        for pos in first..=last {
            let x = rect.center().x + (pos as f32 - center) * step - cell_w / 2.0;
            let cell = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(cell_w, cell_h));
            if !cell.intersects(rect) {
                continue;
            }
            let gi = self.view[pos];
            let r = ui.interact(cell.intersect(rect), ui.scope_id().with(("filmstrip-cell", pos)), Sense::click());
            let dist = pos.abs_diff(self.cur) as i64;
            self.draw_strip_cell(&painter, cell, pos, gi, dist, r.hovered());
            let r = r.on_hover_text(self.groups[gi].stem.clone());
            if r.clicked() {
                clicked = Some((pos, ui.input(|i| i.modifiers)));
            }
        }
        if let Some((pos, m)) = clicked {
            self.strip_click(pos, m);
        }
    }

    fn draw_strip_cell(&mut self, painter: &egui::Painter, cell: Rect, pos: usize, gi: usize, dist: i64, hovered: bool) {
        let g = &self.groups[gi];
        let is_cur = pos == self.cur;
        let in_cmp = self.mode == Mode::Compare && self.cmp_items.contains(&gi);
        let is_sel = self.selected.contains(&gi);
        let bg = if is_sel || in_cmp {
            st::accent_alpha(34)
        } else if hovered {
            st::SURFACE_HOVER
        } else {
            st::SURFACE
        };
        painter.rect_filled(cell, radius::SMALL, bg);
        let dim = g.labels.pick == Pick::Rejected || g.labels.to_delete;
        let (rating, color) = (g.labels.rating, g.color);
        let img_area = cell.shrink(3.0);
        let path = g.display(self.raw_mode).map(|p| p.to_path_buf());
        if let Some(path) = path {
            self.want_image(&path, Level::Thumb, 120 - dist.min(100));
            if let Some((tex, _)) = self.tex.best(&path, Level::Screen) {
                let r = fit_rect(img_area, tex.resolution_vec2());
                let tint = if dim { Color32::from_gray(80) } else { Color32::WHITE };
                painter.add(egui::epaint::RectShape::filled(r, radius::SMALL, tint).with_texture(tex.id(), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))));
            } else {
                painter.rect_filled(img_area.shrink(img_area.height() * 0.1), radius::SMALL, st::CANVAS);
            }
        }
        // Sterne und Farbe klein über dem Bild, damit die Bewertung auch hier sichtbar ist
        if rating > 0 {
            let text = "★".repeat(rating as usize);
            let galley = painter.layout_no_wrap(text, FontId::proportional(font::SMALL), GOLD);
            let at = Pos2::new(img_area.left() + 2.0, img_area.bottom() - galley.size().y - 1.0);
            painter.rect_filled(Rect::from_min_size(at, galley.size()).expand(2.0), radius::SMALL, Color32::from_black_alpha(fotocore::theme::LABEL_ALPHA));
            painter.galley(at, galley, GOLD);
        }
        if color != ColorLabel::None {
            marks::dot(painter, Pos2::new(img_area.right() - 7.0, img_area.top() + 7.0), 4.5, color);
        }
        if is_cur {
            painter.rect_stroke(cell, radius::SMALL, Stroke::new(2.0, st::ACCENT), StrokeKind::Inside);
        } else if in_cmp || is_sel {
            painter.rect_stroke(cell, radius::SMALL, Stroke::new(1.0, st::accent_alpha(140)), StrokeKind::Inside);
        }
    }

    /// Klick im Filmstreifen. Einzelbild: zum Bild springen (Strg/Umschalt wählen wie in der
    /// Galerie aus). Vergleich: ein verglichenes Bild wird aktiv, ein anderes ersetzt das aktive;
    /// mit Strg kommt es zusätzlich in den Vergleich.
    fn strip_click(&mut self, pos: usize, m: Modifiers) {
        let Some(&gi) = self.view.get(pos) else { return };
        if self.mode != Mode::Compare {
            self.set_cur(pos, m.command, m.shift);
            return;
        }
        if let Some(k) = self.cmp_items.iter().position(|&i| i == gi) {
            self.cmp_active = k;
        } else if m.command {
            if self.cmp_items.len() >= MAX_COMPARE {
                self.set_status(tr!("Im Vergleich höchstens {max} Bilder", max = MAX_COMPARE), true);
                return;
            }
            let view = self.cmp_views.get(self.cmp_active).copied().unwrap_or_default();
            self.cmp_views.resize(self.cmp_items.len(), View::default());
            self.cmp_items.push(gi);
            self.cmp_views.push(View { follow_focus: view.scale.is_some(), center: (0.5, 0.5), ..view });
            self.cmp_active = self.cmp_items.len() - 1;
        } else if let Some(slot) = self.cmp_items.get_mut(self.cmp_active) {
            *slot = gi;
            if let Some(v) = self.cmp_views.get_mut(self.cmp_active)
                && v.scale.is_some()
            {
                v.follow_focus = true;
            }
        }
        self.cur = pos;
    }
}

/// Zustand des Filmstreifens: seitliche Verschiebung (in Zellen) gegenüber dem aktuellen Bild.
#[derive(Default)]
pub(super) struct Strip {
    pub cur: usize,
    pub shift: f32,
}
