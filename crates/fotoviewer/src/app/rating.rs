//! Bewerten im Viewer (Sterne, Pick/Reject, „zu löschen“) – schreibt dieselben
//! XMP-Sidecars wie fotoLib – und Sprung nach fotoLib.

use fotocore::trn;
use fotocore::xmp::{Labels, Pick};

use super::*;

const PICK_COLOR: Color32 = Color32::from_rgb(80, 200, 100);
const DELETE_COLOR: Color32 = Color32::from_rgb(200, 90, 230);

/// „★★★☆☆ · Pick“ für Statusmeldungen.
pub(super) fn labels_text(l: &Labels) -> String {
    let mut parts = Vec::new();
    parts.push(stars_text(l.rating));
    match l.pick {
        Pick::Accepted => parts.push(tr!("Pick").into()),
        Pick::Rejected => parts.push(tr!("Abgelehnt").into()),
        _ => {}
    }
    if l.to_delete {
        parts.push(tr!("zu löschen").into());
    }
    parts.join("  ·  ")
}

/// „Keine Sterne“, „1 Stern“, „3 Sterne“ (Statusmeldung und Kontextmenü).
fn stars_text(n: u8) -> String {
    if n == 0 { tr!("Keine Sterne").to_string() } else { trn!(n, "{n} Stern", "{n} Sterne") }
}

impl App {
    /// Gruppe, auf die Bewertung und Menü wirken (Galerie: Auswahl, sonst das angezeigte Bild).
    pub(super) fn target_index(&self) -> usize {
        if self.mode == Mode::Gallery { self.gallery_sel } else { self.index }
    }

    /// Bewertung einer Gruppe (aus den Sidecars, zwischengespeichert).
    pub(super) fn labels_of(&mut self, i: usize) -> Option<Labels> {
        let g = self.groups.get(i)?;
        let key = g.primary().to_path_buf();
        if let Some(l) = self.ratings.get(&key) {
            return *l;
        }
        let l = key.parent().and_then(|dir| fotocore::rating::read(dir, &g.stem, &fotocore::rating::extensions(&g.files)));
        self.ratings.insert(key, l);
        l
    }

    /// Ändert die Bewertung der Zielgruppe und schreibt sie sofort.
    pub(super) fn rate(&mut self, f: impl FnOnce(&mut Labels)) {
        self.rate_at(self.target_index(), f);
    }

    /// Ändert die Bewertung der Gruppe `i` und schreibt sie sofort.
    pub(super) fn rate_at(&mut self, i: usize, f: impl FnOnce(&mut Labels)) {
        let Some(g) = self.groups.get(i).cloned() else { return };
        let primary = g.primary().to_path_buf();
        let Some(dir) = primary.parent().map(Path::to_path_buf) else { return };
        let before = self.labels_of(i).unwrap_or_default();
        let mut l = before;
        f(&mut l);
        let l = Labels::coupled(before, l);
        if l == before && self.ratings.get(&primary).is_some_and(|x| x.is_some()) {
            return;
        }
        let exts = fotocore::rating::extensions(&g.files);
        let jpegs: Vec<PathBuf> = g
            .files
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")))
            .cloned()
            .collect();
        match fotocore::rating::write(&dir, &g.stem, &exts, &jpegs, &l, fotocore::rating::embed_jpeg_setting(), None) {
            Ok(()) => {
                self.ratings.insert(primary, Some(l));
                self.status(labels_text(&l), false);
                // Zwischenspeicher von fotoLib nachziehen (nicht kritisch, fotoLib liest sonst die Sidecar neu)
                let stem = g.stem.clone();
                std::thread::spawn(move || {
                    if let Ok(lib) = fotocore::library::Library::open_default() {
                        let _ = fotocore::rating::store_labels(&lib, &dir, &stem, &exts, &l);
                    }
                });
            }
            Err(e) => self.status(tr!("Bewertung speichern fehlgeschlagen: {e}", e = format!("{e:#}")), true),
        }
    }

    pub(super) fn set_stars(&mut self, n: u8) {
        self.rate(|l| l.rating = n.min(5));
    }

    pub(super) fn toggle_pick(&mut self, p: Pick) {
        self.rate(|l| l.pick = if l.pick == p { Pick::None } else { p });
    }

    /// Tasten zum Bewerten (wie in fotoLib): 0–5, P, X, U, D.
    pub(super) fn rating_keys(&mut self, ctx: &egui::Context) {
        let k = |key: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        for (n, key) in [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5].into_iter().enumerate() {
            if k(key) {
                self.set_stars(n as u8);
            }
        }
        if k(Key::P) {
            self.toggle_pick(Pick::Accepted);
        }
        if k(Key::X) {
            self.toggle_pick(Pick::Rejected);
        }
        if k(Key::U) {
            self.rate(|l| {
                l.pick = Pick::None;
                l.to_delete = false;
            });
        }
        if k(Key::D) {
            self.rate(|l| l.to_delete = !l.to_delete);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.open_in_rating();
        }
    }

    /// Sterne und Pick/Reject als klickbare Leiste (obere Leiste der Einzelansicht).
    pub(super) fn rating_bar(&mut self, ui: &mut egui::Ui) {
        let l = self.labels_of(self.index).unwrap_or_default();
        let r = 7.5;
        let step = 19.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(step * 5.0, 22.0), Sense::click());
        let hover_n = resp.hover_pos().map(|p| (((p.x - rect.left()) / step).floor() as i32 + 1).clamp(1, 5) as u8);
        let painter = ui.painter();
        for n in 1..=5u8 {
            let c = pos2(rect.left() + step * (n as f32 - 0.5), rect.center().y);
            let filled = n <= l.rating;
            let hot = hover_n.is_some_and(|h| n <= h);
            let color = if hot {
                crate::theme::GOLD.gamma_multiply(if filled { 1.0 } else { 0.7 })
            } else if filled {
                crate::theme::GOLD
            } else {
                Color32::from_gray(105)
            };
            paint_star(painter, c, r, filled || hot, color);
        }
        let resp = resp.on_hover_text(tr!("Sterne vergeben (Tasten 0–5) – nochmal auf denselben Stern: keine"));
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked()
            && let Some(n) = hover_n
        {
            self.set_stars(if l.rating == n { 0 } else { n });
        }
        ui.add_space(4.0);
        if mark_button(ui, l.pick == Pick::Accepted, PICK_COLOR, true).on_hover_text(tr!("Pick (P)")).clicked() {
            self.toggle_pick(Pick::Accepted);
        }
        if mark_button(ui, l.pick == Pick::Rejected, crate::theme::ERROR, false).on_hover_text(tr!("Ablehnen (X)")).clicked() {
            self.toggle_pick(Pick::Rejected);
        }
        if l.to_delete {
            ui.label(RichText::new(tr!("zu löschen")).color(DELETE_COLOR)).on_hover_text(tr!("Zum Löschen vorgemerkt (D)"));
        }
    }

    /// Bewertungs-Einträge fürs Kontextmenü.
    pub(super) fn rating_menu(&mut self, ui: &mut egui::Ui) {
        let l = self.labels_of(self.target_index()).unwrap_or_default();
        ui.menu_button(tr!("Bewertung"), |ui| {
            for n in (0..=5u8).rev() {
                let text = stars_text(n);
                if ui.add(egui::Button::new(text).shortcut_text(n.to_string()).selected(l.rating == n)).clicked() {
                    self.set_stars(n);
                    ui.close();
                }
            }
            ui.separator();
            if ui.add(egui::Button::new(tr!("Pick")).shortcut_text("P").selected(l.pick == Pick::Accepted)).clicked() {
                self.toggle_pick(Pick::Accepted);
                ui.close();
            }
            if ui.add(egui::Button::new(tr!("Ablehnen")).shortcut_text("X").selected(l.pick == Pick::Rejected)).clicked() {
                self.toggle_pick(Pick::Rejected);
                ui.close();
            }
            if ui.add(egui::Button::new(tr!("Markierung entfernen")).shortcut_text("U")).clicked() {
                self.rate(|l| {
                    l.pick = Pick::None;
                    l.to_delete = false;
                });
                ui.close();
            }
            if ui.add(egui::Button::new(tr!("Zum Löschen vormerken")).shortcut_text("D").selected(l.to_delete)).clicked() {
                self.rate(|l| l.to_delete = !l.to_delete);
                ui.close();
            }
        });
        if ui.add(egui::Button::new(tr!("In fotoLib öffnen")).shortcut_text(tr!("Strg+B"))).clicked() {
            self.open_in_rating();
            ui.close();
        }
    }

    /// Kleine Bewertungsanzeige auf einer Miniatur (unten links).
    pub(super) fn paint_thumb_labels(&mut self, painter: &egui::Painter, i: usize, thumb: Rect) {
        let Some(l) = self.labels_of(i) else { return };
        let mark = match l.pick {
            Pick::Accepted => Some((PICK_COLOR, true)),
            Pick::Rejected => Some((crate::theme::ERROR, false)),
            _ => None,
        };
        let n = l.rating as usize;
        if n == 0 && mark.is_none() && !l.to_delete {
            return;
        }
        let r = 5.0;
        let w = n as f32 * 12.0 + if mark.is_some() { 16.0 } else { 0.0 } + if l.to_delete { 12.0 } else { 0.0 };
        let bg = Rect::from_min_size(pos2(thumb.left() + 5.0, thumb.bottom() - 20.0), vec2(w + 6.0, 16.0));
        painter.rect_filled(bg, 3.0, Color32::from_black_alpha(170));
        let mut x = bg.left() + 3.0 + 6.0;
        for _ in 0..n {
            paint_star(painter, pos2(x, bg.center().y), r, true, crate::theme::GOLD);
            x += 12.0;
        }
        if let Some((c, check)) = mark {
            paint_mark(painter, Rect::from_center_size(pos2(x + 2.0, bg.center().y), vec2(11.0, 11.0)), c, check);
            x += 16.0;
        }
        if l.to_delete {
            painter.circle_filled(pos2(x, bg.center().y), 4.0, DELETE_COLOR);
        }
    }

    /// Öffnet das aktuelle Bild in fotoLib (gleicher Ordner, Bild ausgewählt).
    pub(super) fn open_in_rating(&mut self) {
        let i = self.target_index();
        let Some(path) = self.groups.get(i).map(|g| g.primary().to_path_buf()) else { return };
        let exe = fotocore::os::sibling_exe("fotolib");
        let Some(exe) = exe.filter(|e| e.is_file()) else {
            self.status(tr!("fotoLib nicht gefunden (fotolib.exe neben fotoviewer.exe erwartet)."), true);
            return;
        };
        match std::process::Command::new(&exe).arg("--select").arg(&path).spawn() {
            Ok(_) => self.status(tr!("Öffne in fotoLib …"), false),
            Err(e) => self.status(tr!("fotoLib starten: {e}", e), true),
        }
    }

    /// Klickflächen am linken und rechten Rand zum Blättern. Gibt `true` zurück,
    /// wenn eine davon geklickt wurde.
    pub(super) fn edge_buttons(&mut self, ui: &mut egui::Ui, view: Rect) -> bool {
        if self.minimal {
            return false;
        }
        let n = self.groups.len();
        let w = (view.width() * 0.08).clamp(48.0, 110.0);
        let mut clicked = false;
        let pointer = ui.ctx().input(|i| i.pointer.hover_pos());
        for (left, enabled) in [(true, self.index > 0), (false, self.index + 1 < n)] {
            if !enabled {
                continue;
            }
            let zone = if left {
                Rect::from_min_max(view.min, pos2(view.left() + w, view.bottom()))
            } else {
                Rect::from_min_max(pos2(view.right() - w, view.top()), view.max)
            };
            // Videosteuerung unten frei lassen
            let zone = Rect::from_min_max(zone.min, pos2(zone.max.x, zone.max.y - 70.0));
            let id = ui.scope_id().with(("edge", left));
            let resp = ui.interact(zone, id, Sense::click());
            let near = pointer.is_some_and(|p| zone.contains(p));
            let alpha = if resp.hovered() { 1.0 } else if near { 0.6 } else { 0.0 };
            if alpha > 0.0 {
                let painter = ui.painter_at(zone);
                let c = pos2(if left { zone.left() + w * 0.45 } else { zone.right() - w * 0.45 }, zone.center().y);
                painter.circle_filled(c, 22.0, Color32::from_black_alpha((150.0 * alpha) as u8));
                let s = 7.0;
                let dir = if left { -1.0 } else { 1.0 };
                let pts = vec![pos2(c.x - dir * s * 0.5, c.y - s), pos2(c.x + dir * s * 0.7, c.y), pos2(c.x - dir * s * 0.5, c.y + s)];
                painter.add(egui::Shape::line(pts, Stroke::new(2.5, Color32::from_white_alpha((235.0 * alpha) as u8))));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let resp = resp.on_hover_text(if left { tr!("Vorheriges Bild") } else { tr!("Nächstes Bild") });
            if resp.clicked() {
                self.request(After::Go(if left { self.index - 1 } else { self.index + 1 }));
                clicked = true;
            }
        }
        clicked
    }
}

/// Fünfzackiger Stern (gefüllt: Fünfeck + fünf Spitzen, da egui nur konvexe Flächen füllt).
fn paint_star(p: &egui::Painter, c: Pos2, r: f32, filled: bool, color: Color32) {
    let inner = r * 0.42;
    let pt = |k: usize, rad: f32| {
        let a = std::f32::consts::PI * (k as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
        pos2(c.x + rad * a.cos(), c.y + rad * a.sin())
    };
    let outline: Vec<Pos2> = (0..10).map(|k| pt(k, if k % 2 == 0 { r } else { inner })).collect();
    if filled {
        let pentagon: Vec<Pos2> = (0..5).map(|k| pt(2 * k + 1, inner)).collect();
        p.add(egui::Shape::convex_polygon(pentagon, color, Stroke::NONE));
        for k in 0..5 {
            let tip = vec![pt(2 * k, r), pt(2 * k + 1, inner), pt((2 * k + 9) % 10, inner)];
            p.add(egui::Shape::convex_polygon(tip, color, Stroke::NONE));
        }
    } else {
        p.add(egui::Shape::closed_line(outline, Stroke::new(1.2, color)));
    }
}

/// Häkchen (Pick) oder Kreuz (Ablehnen).
fn paint_mark(p: &egui::Painter, r: Rect, color: Color32, check: bool) {
    let s = Stroke::new(2.0, color);
    if check {
        p.add(egui::Shape::line(vec![pos2(r.left(), r.center().y), pos2(r.left() + r.width() * 0.38, r.bottom()), pos2(r.right(), r.top())], s));
    } else {
        p.line_segment([r.left_top(), r.right_bottom()], s);
        p.line_segment([r.right_top(), r.left_bottom()], s);
    }
}

/// Kleiner Umschaltknopf mit Häkchen bzw. Kreuz.
fn mark_button(ui: &mut egui::Ui, on: bool, color: Color32, check: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 22.0), Sense::click());
    let bg = if on {
        color.gamma_multiply(0.25)
    } else if resp.hovered() {
        Color32::from_white_alpha(18)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 4.0, bg);
    let c = if on { color } else if resp.hovered() { Color32::from_gray(200) } else { Color32::from_gray(130) };
    paint_mark(ui.painter(), Rect::from_center_size(rect.center(), vec2(11.0, 11.0)), c, check);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}
