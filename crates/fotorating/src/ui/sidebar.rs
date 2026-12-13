//! Seitenleiste: Abschnitte mit Importen, Favoriten und Ordnerbaum, Kontextmenü eines Ordners
//! sowie die Zeilen-Bausteine (`tree_row`, `source_row`), die auch die Alben nutzen.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::tr;

use crate::db::{FolderInfo, Source};
use crate::event;
use crate::folder_tree;
use crate::style as st;

use super::persons::face_scan_text;
use super::{App, GOLD};

impl App {
    /// Abschnittsüberschrift zum Auf-/Zuklappen. Gibt zurück, ob der Abschnitt offen ist.
    pub(super) fn section_header(&mut self, ui: &mut egui::Ui, id: &str, title: &str, extra: Option<usize>) -> bool {
        let open = !self.settings.collapsed_sections.iter().any(|s| s == id);
        ui.add_space(space::M);
        let text = match extra {
            Some(n) => format!("{}  {n}", title.to_uppercase()),
            None => title.to_uppercase(),
        };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::click());
        let p = ui.painter_at(rect);
        let col = if resp.hovered() { st::TEXT } else { st::MUTED };
        draw_chevron(&p, Pos2::new(rect.left() + 6.0, rect.center().y), open, col);
        p.text(Pos2::new(rect.left() + 16.0, rect.center().y), Align2::LEFT_CENTER, text, st::semibold(font::SMALL), col);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            if open {
                self.settings.collapsed_sections.push(id.to_string());
            } else {
                self.settings.collapsed_sections.retain(|s| s != id);
            }
            self.settings.save();
        }
        ui.add_space(space::XS);
        open
    }

    fn is_favorite(&self, p: &Path) -> bool {
        let k = folder_tree::key(p);
        self.settings.favorite_folders.iter().any(|f| folder_tree::key(Path::new(f)) == k)
    }

    fn toggle_favorite(&mut self, p: &Path) {
        if self.is_favorite(p) {
            let k = folder_tree::key(p);
            self.settings.favorite_folders.retain(|f| folder_tree::key(Path::new(f)) != k);
        } else {
            self.settings.favorite_folders.push(p.to_string_lossy().to_string());
        }
        self.settings.save();
    }

    fn set_expanded(&mut self, keys: &[String], open: bool) {
        for k in keys {
            if open {
                if !self.settings.expanded_folders.contains(k) {
                    self.settings.expanded_folders.push(k.clone());
                }
            } else {
                self.settings.expanded_folders.retain(|e| e != k);
            }
        }
        self.settings.save();
    }

    /// Klappt die Ordner oberhalb von `p` auf, damit er im Baum sichtbar ist.
    pub(super) fn reveal_folder(&mut self, p: &Path) {
        let keys: Vec<String> = p.ancestors().skip(1).map(folder_tree::key).filter(|k| !k.is_empty()).collect();
        let keys: Vec<String> = keys.into_iter().filter(|k| folder_tree::find(&self.folder_tree, Path::new(k)).is_some()).collect();
        if keys.iter().any(|k| !self.settings.expanded_folders.contains(k)) {
            self.set_expanded(&keys, true);
        }
    }

    /// Kontextmenü eines Ordners in der Seitenleiste.
    pub(super) fn folder_menu(&mut self, ui: &mut egui::Ui, path: &Path, own: i64, open: Option<&mut Option<Source>>) {
        if own > 0 && ui.button(tr!("Öffnen")).clicked() {
            if let Some(o) = open {
                *o = Some(Source::Folder(path.to_path_buf()));
            }
            ui.close();
        }
        let fav = self.is_favorite(path);
        if ui.button(if fav { tr!("☆ Aus Favoriten entfernen") } else { tr!("★ Zu Favoriten hinzufügen") }).clicked() {
            self.toggle_favorite(path);
            ui.close();
        }
        if let Some(node) = folder_tree::find(&self.folder_tree, path).cloned()
            && !node.children.is_empty()
        {
            ui.separator();
            let mut keys = Vec::new();
            folder_tree::all_parents(&node, &mut keys);
            if ui.button(tr!("Alle Unterordner aufklappen")).clicked() {
                self.set_expanded(&keys, true);
                ui.close();
            }
            if ui.button(tr!("Alle Unterordner zuklappen")).clicked() {
                self.set_expanded(&keys, false);
                ui.close();
            }
        }
        ui.separator();
        let has_event = path.file_name().is_some_and(|n| !event::split_name(&n.to_string_lossy()).1.is_empty());
        if ui.button(if has_event { tr!("Ereignis ändern …") } else { tr!("Ereignis hinzufügen …") }).clicked() {
            self.open_event_dialog(path);
            ui.close();
        }
        if ui.button(tr!("In diesem Ordner suchen …")).on_hover_text(tr!("Filter über diesen Ordner und alle Unterordner")).clicked() {
            self.search_in_folder(path);
            ui.close();
        }
        if ui
            .button(tr!("Umsortieren …"))
            .on_hover_text(tr!("Fotos dieses Ordners nach einem Schema (wie fotoSync) in einen Zielordner einsortieren – mit Prüfung auf Konflikte und Duplikate"))
            .clicked()
        {
            self.open_resort(path);
            ui.close();
        }
        if ui
            .button(tr!("EXIF-Daten ändern …"))
            .on_hover_text(tr!("Für alle Fotos dieses Ordners samt Unterordnern: Aufnahmedatum, Kamera, Objektiv, Titel, Urheber … (XMP-Sidecars)"))
            .clicked()
        {
            self.open_exif_folder(path);
            ui.close();
        }
        if ui.button(tr!("Neu einlesen")).clicked() {
            self.start_scan(path.to_path_buf());
            ui.close();
        }
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().to_string());
        self.recompute_button(ui, tr!("Bildqualität neu berechnen …"), |_| {
            (fotocore::quality_redo::Scope::Folder(path.to_string_lossy().to_string()), tr!("Ordner „{name}“ samt Unterordnern", name))
        });
        ui.separator();
        if ui
            .button(tr!("Ganzen Ordner zum Löschen vormerken …"))
            .on_hover_text(tr!("Alle Aufnahmen dieses Ordners und seiner Unterordner vormerken – gelöscht wird erst mit „Vorgemerkte jetzt löschen“"))
            .clicked()
        {
            self.ask_mark_folder(path, true);
            ui.close();
        }
        if ui.button(tr!("Vormerkung im Ordner aufheben …")).clicked() {
            self.ask_mark_folder(path, false);
            ui.close();
        }
        ui.separator();
        if ui.button(tr!("Gesichter in diesem Ordner suchen")).on_hover_text(tr!("Mit Unterordnern, im Hintergrund – Fortschritt unten in der Statusleiste")).clicked() {
            self.faces.scan_folder(path);
            ui.close();
        }
        if ui.button(tr!("Im {fm} öffnen", fm = fotocore::os::FILE_MANAGER)).clicked() {
            if let Err(e) = fotocore::os::open(path) {
                log::warn!("{e:#}");
            }
            ui.close();
        }
        ui.separator();
        self.backup_folder_menu(ui, path);
        ui.separator();
        if self.in_library(path) && path.is_dir() {
            if ui.button(tr!("Neuer Unterordner …")).on_hover_text(tr!("Leeren Ordner auf der Platte anlegen, z. B. um Fotos hineinzuziehen")).clicked() {
                self.ask_new_folder(path);
                ui.close();
            }
            if !self.is_root(path)
                && ui
                    .button(RichText::new(tr!("Ordner löschen …")).color(st::REJECT))
                    .on_hover_text(tr!("Ordner samt Inhalt in den Papierkorb verschieben – mit Rückfrage"))
                    .clicked()
            {
                self.ask_delete_folder(path);
                ui.close();
            }
        }
        if ui
            .button(tr!("Aus Library entfernen …"))
            .on_hover_text(tr!("Ordner samt Unterordnern aus fotoLib entfernen – die Dateien auf der Platte bleiben unverändert"))
            .clicked()
        {
            self.ask_remove_folder(path);
            ui.close();
        }
    }

    pub(super) fn ui_sources(&mut self, ui: &mut egui::Ui) {
        let mut open = None;
        egui::ScrollArea::vertical().id_salt("sources").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;

            // Bibliothek und Alben
            self.ui_albums_section(ui, &mut open);

            // Ordnerbaum (Favoriten stehen als eigene, aufklappbare Wurzeln oben)
            if self.section_header(ui, "ordner", tr!("Ordner"), None) {
                ui.add(fotocore::ui_kit::text_field(&mut self.folder_filter).hint_text(tr!("🔍 Ordner filtern …")).desired_width(f32::INFINITY));
                ui.add_space(space::XS);
                let filter = self.folder_filter.to_lowercase();
                if !filter.is_empty() {
                    // Suche: flache Trefferliste
                    let shown: Vec<FolderInfo> =
                        self.folders.iter().filter(|f| f.path.to_string_lossy().to_lowercase().contains(&filter)).take(400).cloned().collect();
                    for f in shown {
                        let sel = self.source == Some(Source::Folder(f.path.clone()));
                        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.path.display().to_string());
                        let fav = self.is_favorite(&f.path);
                        let fs = self.face_scan.get(&folder_tree::key(&f.path)).copied();
                        let r = tree_row(ui, 0, None, sel, Some(fav), &name, f.groups as usize, fs);
                        let r = r.on_hover_text(hover_with_faces(&f.path, fs));
                        self.drop_target(ui, &r.row, &f.path);
                        self.folder_drag_source(ui, &r.row, &f.path);
                        if r.row.clicked() {
                            if r.star_hit {
                                self.toggle_favorite(&f.path);
                            } else {
                                open = Some(Source::Folder(f.path.clone()));
                            }
                        }
                        r.row.context_menu(|ui| self.folder_menu(ui, &f.path, f.groups, Some(&mut open)));
                    }
                } else {
                    if self.folder_tree.is_empty() {
                        ui.label(RichText::new(tr!("Noch keine Ordner – „+ Ordner“ nimmt einen Ordner auf")).color(st::FAINT));
                    }
                    let expanded: HashSet<String> = self.settings.expanded_folders.iter().cloned().collect();
                    // Favoriten als zusätzliche Wurzeln (eigener Aufklapp-Zustand), danach der ganze Baum
                    let mut fav_roots: Vec<folder_tree::Node> = Vec::new();
                    for f in &self.settings.favorite_folders {
                        let path = PathBuf::from(f);
                        if self.hidden.folder_hidden(&path) {
                            continue;
                        }
                        if let Some(mut n) = folder_tree::find(&self.folder_tree, &path).cloned() {
                            let name = path.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
                            // „06“ allein sagt wenig: bei Monats-/Jahresordnern den übergeordneten dazu
                            let parent = path.parent().and_then(|p| p.file_name()).map(|x| x.to_string_lossy().to_string());
                            n.name = match parent {
                                Some(p) if name.len() <= 4 && name.chars().all(|c| c.is_ascii_digit()) => format!("{p}{}{name}", fotocore::os::SEP),
                                _ => name,
                            };
                            fav_roots.push(n);
                        }
                    }
                    let fav_rows = folder_tree::rows_with(&fav_roots, &expanded, folder_tree::FAV_PREFIX);
                    let n_fav = fav_rows.len();
                    let all_rows: Vec<(folder_tree::Row, &str)> = fav_rows
                        .into_iter()
                        .map(|r| (r, folder_tree::FAV_PREFIX))
                        .chain(folder_tree::rows(&self.folder_tree, &expanded).into_iter().map(|r| (r, "")))
                        .collect();
                    for (i, (row, prefix)) in all_rows.into_iter().enumerate() {
                        if i == n_fav && n_fav > 0 {
                            ui.add_space(space::XS);
                            ui.separator();
                            ui.add_space(space::XS);
                        }
                        let sel = self.source == Some(Source::Folder(row.path.clone()));
                        let fav = self.is_favorite(&row.path);
                        let chevron = row.has_children.then_some(row.open);
                        let name = if !prefix.is_empty() && row.depth == 0 { format!("★ {}", row.name) } else { row.name.clone() };
                        let fs = self.face_scan.get(&folder_tree::key(&row.path)).copied();
                        let r = tree_row(ui, row.depth, chevron, sel, Some(fav), &name, row.total as usize, fs);
                        let r = r.on_hover_text(hover_with_faces(&row.path, fs));
                        self.drop_target(ui, &r.row, &row.path);
                        self.folder_drag_source(ui, &r.row, &row.path);
                        // Pfeil: nur auf-/zuklappen. Ordnername: aufklappen und den Ordner samt
                        // Unterordnern anzeigen.
                        if r.row.clicked() {
                            let key = format!("{prefix}{}", folder_tree::key(&row.path));
                            if r.star_hit {
                                self.toggle_favorite(&row.path);
                            } else if r.chevron_hit {
                                self.set_expanded(&[key], !row.open);
                            } else {
                                if row.has_children && !row.open {
                                    self.set_expanded(&[key], true);
                                }
                                if row.total > 0 {
                                    open = Some(Source::Folder(row.path.clone()));
                                }
                            }
                        }
                        r.row.context_menu(|ui| self.folder_menu(ui, &row.path, row.total, Some(&mut open)));
                    }
                }
            }

            // Importe
            if self.section_header(ui, "importe", tr!("Importe"), Some(self.imports.len())) {
                if self.imports.is_empty() {
                    ui.label(RichText::new(tr!("Noch keine Importe")).color(st::FAINT));
                }
                for imp in self.imports.iter().take(60) {
                    let sel = self.source == Some(Source::Import(imp.id));
                    let date = imp.started.replace('T', " ");
                    let date = &date[..date.len().min(16)];
                    let what = [imp.source.as_str(), imp.event.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
                    if source_row(ui, sel, date, Some(&what), imp.groups as usize).clicked() {
                        open = Some(Source::Import(imp.id));
                    }
                }
            }

            // Library-Ordner und laufende Scans
            if (!self.roots.is_empty() || !self.scans.is_empty()) && self.section_header(ui, "library", tr!("Library-Ordner"), None) {
                self.ui_library_roots(ui);
            }
            let mut cancel = None;
            for (i, s) in self.scans.iter().enumerate() {
                let p = s.progress.lock().unwrap();
                ui.horizontal(|ui| {
                    let text = if !s.started {
                        if ui.small_button("×").on_hover_text(tr!("Aus der Warteschlange nehmen")).clicked() {
                            cancel = Some(i);
                        }
                        tr!("{dir}: wartet", dir = s.root.display())
                    } else {
                        ui.spinner();
                        if p.0 == 0 {
                            tr!("{dir}: suche Fotos …", dir = s.root.display())
                        } else {
                            tr!("{dir}: {checked} geprüft, {new} neu", dir = s.root.display(), checked = p.0, new = p.1)
                        }
                    };
                    ui.add(egui::Label::new(RichText::new(text).color(st::MUTED)).truncate()).on_hover_text(s.root.display().to_string());
                });
            }
            if let Some(i) = cancel {
                self.scans.remove(i);
            }
            self.ui_indexer_progress(ui);
            ui.add_space(space::L);
        });
        if let Some(s) = open {
            self.open(s);
        }
    }
}

/// Eintrag in der Seitenleiste: Titel, optional zweite Zeile, Anzahl rechts.
struct TreeResp {
    row: egui::Response,
    chevron_hit: bool,
    star_hit: bool,
}

impl TreeResp {
    fn on_hover_text(self, text: String) -> TreeResp {
        TreeResp { row: self.row.on_hover_text(text), ..self }
    }
}

/// Kleines Personen-Symbol (Kopf und Schultern) für „Gesichter untersucht“.
fn draw_person(p: &egui::Painter, c: Pos2, color: Color32) {
    p.circle_filled(c + Vec2::new(0.0, -2.6), 2.6, color);
    let pts: Vec<Pos2> = (0..=12)
        .map(|i| {
            let a = std::f32::consts::PI * i as f32 / 12.0;
            c + Vec2::new(-4.6 * a.cos(), 5.4 - 4.2 * a.sin())
        })
        .collect();
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Dreieck zum Auf-/Zuklappen (gezeichnet, unabhängig von der Schrift).
fn draw_chevron(p: &egui::Painter, c: Pos2, open: bool, color: Color32) {
    let pts = if open {
        vec![c + Vec2::new(-4.0, -2.0), c + Vec2::new(4.0, -2.0), c + Vec2::new(0.0, 3.0)]
    } else {
        vec![c + Vec2::new(-2.0, -4.0), c + Vec2::new(3.0, 0.0), c + Vec2::new(-2.0, 4.0)]
    };
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Zeile im Ordnerbaum: Einrückung, Auf-/Zuklapp-Dreieck (`chevron` = Some(offen)),
/// Name, rechts in festen Spalten: Anzahl, Stand der Gesichtersuche (`faces` = (Aufnahmen,
/// untersucht), Symbol nur wenn etwas untersucht ist) und Favoritenstern (`fav`; Some(false) =
/// nur beim Überfahren sichtbar).
fn tree_row(ui: &mut egui::Ui, depth: usize, chevron: Option<bool>, sel: bool, fav: Option<bool>, title: &str, count: usize, faces: Option<(u32, u32)>) -> TreeResp {
    let h = 26.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    let indent = 4.0 + depth as f32 * 14.0;
    let chev_rect = Rect::from_min_size(Pos2::new(rect.left() + indent, rect.top()), Vec2::new(16.0, h));
    let mut star_rect = Rect::NOTHING;
    let hovered = resp.hovered();
    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        if sel {
            p.rect_filled(rect, radius::MEDIUM, st::accent_alpha(30));
            p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 6.0), Vec2::new(3.0, h - 12.0)), 1.5, st::ACCENT);
        } else if hovered {
            p.rect_filled(rect, radius::MEDIUM, st::SURFACE);
        }
        if let Some(open) = chevron {
            let over = ui.rect_contains_pointer(chev_rect);
            draw_chevron(&p, chev_rect.center(), open, if over { st::TEXT } else { st::MUTED });
        }
        // Rechts feste Spalten (bündig untereinander): Anzahl · Gesichter · Favoritenstern
        let cy = rect.center().y;
        let mut col = rect.right() - 4.0;
        if fav.is_some() {
            star_rect = Rect::from_min_max(Pos2::new(col - 18.0, rect.top()), Pos2::new(col, rect.bottom()));
            col = star_rect.left();
        }
        let face_c = Pos2::new(col - 7.0, cy);
        col -= 16.0;
        let n = p.text(Pos2::new(col, cy), Align2::RIGHT_CENTER, count.to_string(), FontId::proportional(font::CAPTION), st::FAINT);
        if let Some((total, done)) = faces
            && total > 0
            && done > 0
        {
            let color = if done >= total { st::PICK } else { Color32::from_rgb(230, 150, 40) };
            draw_person(&p, face_c, color);
        }
        let is_fav = fav == Some(true);
        if fav.is_some() && (is_fav || hovered) {
            let over = ui.rect_contains_pointer(star_rect);
            let (g, c) = if is_fav { ("★", GOLD) } else { ("☆", if over { st::TEXT } else { st::FAINT }) };
            p.text(star_rect.center(), Align2::CENTER_CENTER, g, FontId::proportional(font::BODY), c);
        }
        let right = n.left() - 4.0;
        let tp = ui.painter_at(Rect::from_min_max(rect.min, Pos2::new(right, rect.max.y)));
        let tc = if sel { st::TEXT } else { Color32::from_gray(205) };
        tp.text(Pos2::new(chev_rect.right() + 2.0, rect.center().y), Align2::LEFT_CENTER, title, FontId::proportional(font::BODY - 0.5), tc);
    }
    let at = resp.interact_pointer_pos();
    let chevron_hit = chevron.is_some() && at.is_some_and(|p| chev_rect.contains(p));
    let star_hit = fav.is_some() && at.is_some_and(|p| star_rect.contains(p));
    TreeResp { row: resp.on_hover_cursor(egui::CursorIcon::PointingHand), chevron_hit, star_hit }
}

pub(super) fn source_row(ui: &mut egui::Ui, sel: bool, title: &str, sub: Option<&str>, count: usize) -> egui::Response {
    let h = if sub.is_some() { 44.0 } else { 30.0 };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        if sel {
            p.rect_filled(rect, radius::MEDIUM, st::accent_alpha(30));
            p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 7.0), Vec2::new(3.0, h - 14.0)), 1.5, st::ACCENT);
        } else if resp.hovered() {
            p.rect_filled(rect, radius::MEDIUM, st::SURFACE);
        }
        // Anzahl in derselben Spalte wie im Ordnerbaum (rechts davon Gesichter und Stern)
        let n = p.text(rect.right_center() - Vec2::new(4.0 + 18.0 + 16.0, 0.0), Align2::RIGHT_CENTER, count.to_string(), FontId::proportional(font::CAPTION), st::FAINT);
        let tp = ui.painter_at(Rect::from_min_max(rect.min, Pos2::new(n.left() - 8.0, rect.max.y)));
        let tc = if sel { st::TEXT } else { Color32::from_gray(205) };
        match sub {
            Some(s) => {
                tp.text(rect.left_top() + Vec2::new(12.0, 6.0), Align2::LEFT_TOP, title, st::semibold(font::BODY - 0.5), tc);
                tp.text(rect.left_top() + Vec2::new(12.0, 25.0), Align2::LEFT_TOP, s, FontId::proportional(font::CAPTION), st::MUTED);
            }
            None => {
                tp.text(rect.left_center() + Vec2::new(12.0, 0.0), Align2::LEFT_CENTER, title, FontId::proportional(font::BODY - 0.5), tc);
            }
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Tooltip einer Ordnerzeile: Pfad und Stand der Gesichtersuche.
fn hover_with_faces(path: &Path, fs: Option<(u32, u32)>) -> String {
    let t = face_scan_text(fs);
    if t.is_empty() { path.display().to_string() } else { format!("{}\n{t}", path.display()) }
}
