//! Bildanzeige in Einzelbild und Vergleich: Bild mit Zoom und Verschieben zeichnen
//! (`draw_image`), Gesichter im Einzelbild und die Vergleichsansicht.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::tr;
use fotocore::xmp::Pick;

use crate::loader::Level;
use crate::style as st;

use super::loupe;
use super::grid::empty_hint;
use super::{App, View, ViewChange, LoupeFace, GOLD, PICK_GREEN, REJECT_RED, DELETE_PURPLE, MARQUEE_MIN, short_err};

impl App {
    /// Zeichnet ein Bild in `rect` mit Zoom/Schwenken. Gibt eine Ansichtsänderung zurück
    /// (für synchrones Schwenken im Vergleich). `edge_nav`: Klick am Rand blättert.
    fn draw_image(&mut self, ui: &mut egui::Ui, rect: Rect, gi: usize, view: &mut View, prio_boost: i64, id: egui::Id, edge_nav: bool) -> Option<ViewChange> {
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, loupe::bg_color(self.settings.image_bg));
        let Some(path) = self.display_path(gi) else {
            let kinds = self.groups.get(gi).map(|g| g.kinds_label()).unwrap_or_default();
            painter.text(rect.center(), Align2::CENTER_CENTER, format!("{kinds}: keine Vorschau (HEIF wird noch nicht unterstützt)"), FontId::proportional(font::HEADING), st::MUTED);
            return None;
        };
        self.want_info(&path, 950 + prio_boost);
        self.want_image(&path, Level::Screen, 900 + prio_boost);
        self.want_image(&path, Level::Thumb, 880 + prio_boost);
        let info = self.infos.get(&path).copied();
        if view.follow_focus {
            if let Some(i) = info {
                view.center = i.focus.unwrap_or((0.5, 0.5));
                view.follow_focus = false;
            }
        }
        let ppp = ui.ctx().pixels_per_point();
        let best = self.tex.best(&path, Level::Full);
        let img_size = match (info, &best) {
            (Some(i), _) => Vec2::new(i.size[0] as f32, i.size[1] as f32),
            (None, Some((t, _))) => t.resolution_vec2(),
            (None, None) => Vec2::new(3.0, 2.0),
        };
        let fit = (rect.width() / img_size.x).min(rect.height() / img_size.y);
        let fit_phys = fit * ppp;
        let scale_pts = view.scale.map(|s| s / ppp).unwrap_or(fit);
        let disp = img_size * scale_pts;
        // Eingepasst oder kleiner: mittig mit Rand; größer: Ausschnitt um `center`
        let zoomed = loupe::zoomed_in(view.scale, fit_phys);
        let img_rect = if !zoomed {
            Rect::from_center_size(rect.center(), disp)
        } else {
            let c = Vec2::new(view.center.0 * disp.x, view.center.1 * disp.y);
            Rect::from_min_size(rect.center() - c, disp)
        };
        self.last_img_rect = img_rect;
        // Originalqualität nötig? (Zoom oder Anzeige größer als die Vorschau)
        let screen_tex = self.tex.get(&path, Level::Screen);
        let need_full = zoomed || screen_tex.as_ref().is_some_and(|t| disp.x * ppp > t.resolution()[0] as f32 * 1.05);
        if need_full {
            self.want_image(&path, Level::Full, 1000 + prio_boost);
        }
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        match &best {
            Some((tex, level)) => {
                painter.image(tex.id(), img_rect, uv, Color32::WHITE);
                if need_full && *level != Level::Full {
                    st::chip(&painter, rect.right_top() + Vec2::new(-space::M, space::M), Align2::RIGHT_TOP, "Original wird geladen …", st::TEXT, FontId::proportional(font::CAPTION));
                }
            }
            None => {
                let msg = self.tex.failed.get(&(path.clone(), Level::Screen)).map(|e| short_err(e)).unwrap_or_else(|| tr!("lädt …").into());
                painter.text(rect.center(), Align2::CENTER_CENTER, msg, FontId::proportional(font::HEADING), st::MUTED);
            }
        }
        // Fokuspunkt
        if self.settings.show_focus {
            if let Some((fx, fy)) = info.and_then(|i| i.focus) {
                let side = fotocore::quality::FOCUS_REGION * img_size.x.max(img_size.y) * scale_pts;
                let c = img_rect.min + Vec2::new(fx * disp.x, fy * disp.y);
                let manual = info.is_some_and(|i| i.manual);
                let color = if manual { st::MUTED } else { st::FOCUS };
                painter.rect_stroke(Rect::from_center_size(c, Vec2::splat(side.max(10.0))), 1.0, Stroke::new(1.5, color), StrokeKind::Outside);
            }
        }
        // Zoomstufe anzeigen, beim Darüberfahren mit Knöpfen
        let pct = scale_pts * ppp * 100.0;
        let zoom_cmd = loupe::zoom_bar(ui, rect, id, pct, view.scale.is_none(), self.force_overlays);
        // Bild auf/ab (nur im Einzelbild gesetzt, dort gibt es genau eine Ansicht)
        let zoom_cmd = zoom_cmd.or_else(|| self.key_zoom.take().map(loupe::ZoomCmd::Step));

        // Eingaben
        // Rechtsklick neben das Bild: Hintergrund wählen, sonst das Foto-Menü
        let bg_menu_id = id.with("bg-menu");
        if resp.secondary_clicked() {
            let on_bg = resp.interact_pointer_pos().is_some_and(|p| !img_rect.contains(p));
            ui.data_mut(|d| d.insert_temp(bg_menu_id, on_bg));
        }
        let bg_menu: bool = ui.data(|d| d.get_temp(bg_menu_id)).unwrap_or(false);
        resp.context_menu(|ui| if bg_menu { self.bg_menu(ui) } else { self.photo_menu(ui) });
        let mut change = None;
        // Randzone fürs Blättern (nur wenn es in der Richtung ein anderes Bild gibt)
        let edge = if edge_nav { resp.hover_pos().or(resp.interact_pointer_pos()).and_then(|p| loupe::edge_dir(rect, p)).filter(|&d| self.step_pos(d) != self.cur) } else { None };
        // Eingepasst: Ziehen zieht einen Rahmen auf, auf den beim Loslassen gezoomt wird
        // (nur ab einer Mindestgröße, kleine Markierungen bleiben ohne Wirkung)
        let marquee_id = id.with("marquee");
        if !zoomed && resp.drag_started() {
            if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                ui.data_mut(|d| d.insert_temp(marquee_id, p));
            }
        }
        let marquee: Option<Pos2> = ui.data(|d| d.get_temp(marquee_id));
        if let Some(start) = marquee {
            let end = resp.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.latest_pos())).unwrap_or(start);
            let sel = Rect::from_two_pos(start, end).intersect(img_rect);
            let big = sel.width() >= MARQUEE_MIN && sel.height() >= MARQUEE_MIN;
            if resp.dragged() {
                let color = if big { st::ACCENT } else { st::MUTED };
                painter.rect_filled(sel, 0.0, color.gamma_multiply(0.12));
                painter.rect_stroke(sel, 0.0, Stroke::new(1.5, color), StrokeKind::Inside);
            }
            if !resp.dragged() || resp.drag_stopped() {
                ui.data_mut(|d| d.remove::<Pos2>(marquee_id));
                if resp.drag_stopped() && big {
                    let factor = (rect.width() / sel.width()).min(rect.height() / sel.height());
                    let phys = (scale_pts * ppp * factor).clamp(fit * ppp, 8.0);
                    let c = (sel.center() - img_rect.min) / disp;
                    *view = View { scale: Some(phys), center: (c.x.clamp(0.0, 1.0), c.y.clamp(0.0, 1.0)), follow_focus: false };
                    change = Some(ViewChange::Zoom(view.scale));
                }
            }
        } else if resp.dragged() && zoomed {
            let d = resp.drag_delta();
            view.center.0 = (view.center.0 - d.x / disp.x).clamp(0.0, 1.0);
            view.center.1 = (view.center.1 - d.y / disp.y).clamp(0.0, 1.0);
            view.follow_focus = false;
            change = Some(ViewChange::Pan(d * ppp));
        } else if let Some(d) = edge {
            // Am Rand blättert jeder Klick (auch schnell hintereinander), statt zu zoomen
            if resp.clicked() {
                change = Some(ViewChange::Nav(d));
            } else if !resp.dragged() && ui.input(|i| !i.pointer.any_down()) {
                loupe::draw_edge_hint(&painter, rect, d);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        } else if resp.double_clicked() {
            if view.scale.is_some() {
                *view = View::default();
                change = Some(ViewChange::Zoom(None));
            } else if let Some(p) = resp.interact_pointer_pos() {
                let rel = ((p - img_rect.min) / disp).clamp(Vec2::ZERO, Vec2::splat(1.0));
                *view = View { scale: Some(self.settings.zoom), center: (rel.x, rel.y), follow_focus: false };
                change = Some(ViewChange::Zoom(view.scale));
            }
        }
        if resp.hovered() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = (scroll * 0.0025).exp() * zoom;
            if (factor - 1.0).abs() > 1e-3 {
                let old_phys = scale_pts * ppp;
                let new_phys = (old_phys * factor).clamp(loupe::min_zoom(fit_phys), loupe::MAX_ZOOM);
                if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
                    // Punkt unter dem Mauszeiger bleibt stehen
                    let rel = (p - img_rect.min) / disp;
                    let new_disp = img_size * (new_phys / ppp);
                    let off = p - rect.center();
                    view.center = ((rel.x - off.x / new_disp.x).clamp(0.0, 1.0), (rel.y - off.y / new_disp.y).clamp(0.0, 1.0));
                }
                // „Einpassen“ rastet ein, wenn man darüber hinweg zoomt
                let crossed = (old_phys - fit_phys) * (new_phys - fit_phys) < 0.0;
                view.scale = if crossed || (new_phys - fit_phys).abs() <= fit_phys * 0.01 { None } else { Some(new_phys) };
                view.follow_focus = false;
                change = Some(ViewChange::Zoom(view.scale));
                ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
        }
        if let Some(cmd) = zoom_cmd {
            let focus = info.and_then(|i| i.focus);
            match cmd {
                loupe::ZoomCmd::Fit => *view = View::default(),
                loupe::ZoomCmd::Set(z) => loupe::set_zoom(view, z, fit_phys, focus),
                loupe::ZoomCmd::Step(up) => loupe::set_zoom(view, loupe::zoom_step(scale_pts * ppp, fit_phys, up), fit_phys, focus),
            }
            change = Some(ViewChange::Zoom(view.scale));
        }
        change
    }

    pub(super) fn ui_loupe(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, Sense::hover());
        let Some(gi) = self.current_idx() else {
            empty_hint(ui, rect, self.groups.is_empty());
            return;
        };
        if let Some(path) = self.current_video() {
            self.video_loupe(ui, rect, &path);
            self.rating_overlay(ui, rect, gi, None);
            return;
        }
        if self.editing_here() {
            self.edit_loupe(ui, rect);
            return;
        }
        let mut view = self.loupe_view;
        let change = self.draw_image(ui, rect, gi, &mut view, 0, ui.scope_id().with("loupe"), true);
        self.loupe_view = view;
        // Personen aus: Rahmen nur beim Darüberfahren; Klicks bleiben beim Bild (Zoom, Rahmen
        // ziehen), außer auf noch nicht benannten Gesichtern (Klick ordnet zu)
        self.loupe_faces(ui, rect, gi, !self.settings.show_faces);
        let g = self.groups[gi].clone();
        let raw_label = g.raw_label();
        let tag = if !self.raw_mode { None } else if g.video_still().is_some() { Some("PNG") } else if g.raw().is_some() { Some(raw_label.as_str()) } else { None };
        self.rating_overlay(ui, rect, gi, tag);
        if let Some(ViewChange::Nav(d)) = change {
            self.go(d);
        }
    }

    /// Gesichter einer Aufnahme (ohne ignorierte) mit Beschriftung, zwischengespeichert –
    /// für die Rahmen im Einzelbild und die Info-Spalte.
    pub(super) fn faces_of(&mut self, gi: usize) -> Vec<LoupeFace> {
        use fotocore::faces::{STATE_CONFIRMED, STATE_IGNORED, STATE_SUGGESTED};
        let Some(g) = self.groups.get(gi) else { return Vec::new() };
        let key = (g.folder.clone(), g.stem.clone());
        if !self.face_cache.contains_key(&key) {
            let list = fotocore::faces::faces_of_group(&self.lib, &key.0, &key.1).unwrap_or_default();
            let lib = &self.lib;
            let name = |id: Option<i64>| id.and_then(|i| fotocore::faces::person_name(lib, i).ok().flatten()).unwrap_or_default();
            let v: Vec<LoupeFace> = list
                .into_iter()
                .filter(|f| f.state != STATE_IGNORED)
                .map(|f| {
                    let label = match f.state.as_str() {
                        STATE_CONFIRMED => name(f.person_id),
                        STATE_SUGGESTED => format!("{}?", name(f.suggested_id)),
                        _ => "?".to_string(),
                    };
                    LoupeFace { face: f, label }
                })
                .collect();
            if self.face_cache.len() > 500 {
                self.face_cache.clear();
            }
            self.face_cache.insert(key.clone(), v);
        }
        self.face_cache.get(&key).cloned().unwrap_or_default()
    }

    /// Erkannte Gesichter im Einzelbild: Rahmen mit Namen; Klick öffnet das Menü zum
    /// Zuordnen (neue oder bestehende Person), Ändern oder Bestätigen eines Vorschlags.
    fn loupe_faces(&mut self, ui: &mut egui::Ui, clip: Rect, gi: usize, hover_only: bool) {
        use fotocore::faces::{STATE_CONFIRMED, STATE_SUGGESTED};
        let faces = self.faces_of(gi);
        let img = self.last_img_rect;
        if faces.is_empty() || !img.is_positive() {
            return;
        }
        let painter = ui.painter_at(clip);
        for lf in &faces {
            let f = &lf.face;
            let r = Rect::from_min_size(img.min + Vec2::new(f.bx.x * img.width(), f.bx.y * img.height()), Vec2::new(f.bx.w * img.width(), f.bx.h * img.height()));
            if !r.intersects(clip) {
                continue;
            }
            // Gesicht einer ausgeblendeten Person: nur als erkannt markiert, ohne Namen
            let anon = f.state == fotocore::faces::STATE_HIDDEN;
            // Personen aus: benannte Gesichter nur zeigen; unbenannte lassen sich beim
            // Darüberfahren trotzdem anklicken und zuordnen
            let named = f.state == STATE_CONFIRMED;
            let sense = if hover_only && named { Sense::hover() } else { Sense::click() };
            let resp = ui.interact(r.intersect(clip), ui.scope_id().with(("loupe-face", f.id)), sense);
            if hover_only && named {
                if resp.hovered() {
                    let color = if anon { Color32::from_white_alpha(140) } else { Color32::from_white_alpha(210) };
                    painter.rect_stroke(r, 3.0, Stroke::new(2.0, color), StrokeKind::Outside);
                    if !anon && f.state == STATE_CONFIRMED {
                        st::chip(&painter, r.left_top() + Vec2::new(0.0, -4.0), Align2::LEFT_BOTTOM, &lf.label, st::ACCENT, FontId::proportional(font::CAPTION + 0.5));
                    }
                }
                continue;
            }
            let color = match f.state.as_str() {
                STATE_CONFIRMED => st::ACCENT,
                STATE_SUGGESTED => st::INFO,
                _ => Color32::from_white_alpha(210),
            };
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            let width = if resp.hovered() || open { 3.0 } else { 1.5 };
            if hover_only && !(resp.hovered() || open) {
                // unsichtbar, bis die Maus darüber ist
            } else if anon {
                painter.rect_stroke(r, 3.0, Stroke::new(width, Color32::from_white_alpha(140)), StrokeKind::Outside);
            } else {
                painter.rect_stroke(r, 3.0, Stroke::new(width, color), StrokeKind::Outside);
                st::chip(&painter, r.left_top() + Vec2::new(0.0, -4.0), Align2::LEFT_BOTTOM, &lf.label, color, FontId::proportional(font::CAPTION + 0.5));
            }
            let hint = match f.state.as_str() {
                STATE_CONFIRMED => tr!("Klick: Zuordnung ändern"),
                STATE_SUGGESTED => tr!("Vorschlag – Klick: bestätigen, ablehnen oder andere Person"),
                fotocore::faces::STATE_HIDDEN => tr!("Erkanntes Gesicht – Klick: Person zuordnen (neu oder bestehend)"),
                _ => tr!("Unbekannt – Klick: Person zuordnen (neu oder bestehend)"),
            };
            let resp = resp.on_hover_text(hint);
            let opened = resp.clicked() || resp.secondary_clicked();
            if opened {
                self.faces.prepare_menu();
            }
            egui::Popup::menu(&resp)
                .open_memory(opened.then_some(egui::SetOpenCommand::Bool(true)))
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| self.faces.face_menu(ui, f));
        }
    }

    pub(super) fn ui_compare(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        ui.allocate_rect(rect, Sense::hover());
        let n = self.cmp_items.len();
        if n == 0 {
            return;
        }
        // Raster so wählen, dass die Bilder möglichst groß werden (2 nebeneinander, 4 als 2 × 2 …)
        let (cols, rows) = super::nav::compare_grid(n, rect.width(), rect.height(), 30.0);
        self.cmp_cols = cols;
        self.cmp_views.resize(n, View::default());
        let cw = rect.width() / cols as f32;
        let ch = rect.height() / rows as f32;
        let mut change: Option<(usize, ViewChange)> = None;
        for k in 0..n {
            let r = Rect::from_min_size(rect.min + Vec2::new((k % cols) as f32 * cw, (k / cols) as f32 * ch), Vec2::new(cw, ch)).shrink(space::XS);
            let gi = self.cmp_items[k];
            let mut view = self.cmp_views[k];
            let boost = if k == self.cmp_active { 10 } else { 0 };
            let img_rect = Rect::from_min_max(r.min, Pos2::new(r.max.x, r.max.y - 30.0));
            if let Some(c) = self.draw_image(ui, img_rect, gi, &mut view, boost, ui.scope_id().with(("cmp", k)), false) {
                change = Some((k, c));
            }
            self.cmp_views[k] = view;
            if ui.input(|i| (i.pointer.primary_pressed() || i.pointer.secondary_pressed()) && i.pointer.interact_pos().is_some_and(|p| img_rect.contains(p))) {
                self.cmp_active = k;
            }
            let g = self.groups[gi].clone();
            let painter = ui.painter_at(r);
            // Fußzeile
            let foot = Rect::from_min_max(Pos2::new(r.left(), img_rect.bottom()), r.max);
            painter.rect_filled(foot, 0.0, st::PANEL);
            let active = k == self.cmp_active;
            let stroke = if active { Stroke::new(2.0, st::ACCENT) } else { Stroke::new(1.0, st::BORDER) };
            painter.rect_stroke(r, radius::SMALL, stroke, StrokeKind::Inside);
            let y = foot.center().y;
            let mut x = r.left() + space::M;
            let t = painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, &g.stem, st::semibold(font::CAPTION + 0.5), if active { st::TEXT } else { st::MUTED });
            x = t.right() + space::M;
            let t = painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, st::stars(g.labels.rating), FontId::proportional(15.0), if g.labels.rating > 0 { GOLD } else { st::FAINT });
            // Über den Sternen öffnet sich die Bewertungsleiste wie im Einzelbild (nur für dieses Bild)
            let stars_rect = t.expand(space::XS);
            x = t.right() + 10.0;
            let flag = match g.labels.pick {
                Pick::Accepted => Some(("✔ Pick", PICK_GREEN)),
                Pick::Rejected => Some(("✖ Reject", REJECT_RED)),
                _ => None,
            };
            if let Some((f, c)) = flag {
                let t = painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, f, FontId::proportional(font::CAPTION + 0.5), c);
                x = t.right() + 10.0;
            }
            if g.labels.to_delete {
                let t = painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, "🗑 zu löschen", FontId::proportional(font::CAPTION + 0.5), DELETE_PURPLE);
                x = t.right() + 10.0;
            }
            if let Some((text, color, _)) = self.quality_short(gi) {
                painter.text(Pos2::new(x, y), Align2::LEFT_CENTER, text, FontId::proportional(font::CAPTION + 0.5), color);
            }
            let id = ui.scope_id().with(("cmp-ratebar", k));
            let anchor = Pos2::new(stars_rect.left() - space::S, foot.top() - space::XS);
            self.rating_bar(ui, id, stars_rect, anchor, Align2::LEFT_BOTTOM, r.shrink(space::XS), gi, true, self.force_overlays && active);
        }
        // Synchron zoomen/schwenken – mit gehaltener Strg-Taste nur das eine Bild
        let solo = ui.input(|i| i.modifiers.command);
        if let (true, false, Some((src, c))) = (self.linked, solo, change) {
            for k in 0..n {
                if k == src {
                    continue;
                }
                let path = self.display_path(self.cmp_items[k]);
                let info = path.as_ref().and_then(|p| self.infos.get(p)).copied();
                let v = &mut self.cmp_views[k];
                match &c {
                    ViewChange::Pan(d) => {
                        if let (Some(s), Some(i)) = (v.scale, info) {
                            v.center.0 = (v.center.0 - d.x / (i.size[0] as f32 * s)).clamp(0.0, 1.0);
                            v.center.1 = (v.center.1 - d.y / (i.size[1] as f32 * s)).clamp(0.0, 1.0);
                        }
                    }
                    ViewChange::Zoom(None) => *v = View::default(),
                    ViewChange::Nav(_) => {}
                    ViewChange::Zoom(Some(s)) => {
                        if v.scale.is_none() {
                            let f = info.and_then(|i| i.focus);
                            v.center = f.unwrap_or((0.5, 0.5));
                            v.follow_focus = f.is_none();
                        }
                        v.scale = Some(*s);
                    }
                }
            }
        }
    }
}
