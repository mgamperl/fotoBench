//! Zeichnen der Ansichten und Dialoge.

use super::*;
use fotocore::trn;

impl App {
    pub(super) fn top_bar_single(&mut self, ui: &mut egui::Ui) {
        let Some(cur) = self.current().map(Path::to_path_buf) else {
            ui.horizontal(|ui| {
                if ui.button(tr!("Öffnen …")).clicked() {
                    self.open_dialog();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.help_button(ui));
            });
            return;
        };
        let n = self.groups.len();
        let files = self.groups[self.index].files.clone();
        let mut after = None;
        let mut action: Option<&str> = None;
        ui.horizontal(|ui| {
            if ui.button(tr!("Galerie")).on_hover_text(tr!("Galerie (Esc / Enter / G)")).clicked() {
                after = Some(After::Gallery);
            }
            if ui.add_enabled(self.index > 0, egui::Button::new("<")).on_hover_text(tr!("Vorheriges (←)")).clicked() {
                after = Some(After::Go(self.index - 1));
            }
            if ui.add_enabled(self.index + 1 < n, egui::Button::new(">")).on_hover_text(tr!("Nächstes (→, Leertaste)")).clicked() {
                after = Some(After::Go(self.index + 1));
            }
            let count = if self.folder_loaded { format!("{} / {n}", self.index + 1) } else { "… / …".to_string() };
            ui.label(RichText::new(count).weak());
            ui.label(RichText::new(cur.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()).strong());
            if files.len() > 1 {
                ui.separator();
                for (i, f) in files.iter().enumerate() {
                    if ui.selectable_label(i == self.variant.min(files.len() - 1), ext_label(f)).on_hover_text(tr!("Format umschalten (Tab)")).clicked() {
                        after = Some(After::Variant(i));
                    }
                }
            }
            ui.separator();
            ui.scope(|ui| self.rating_bar(ui));

            let video = fotocore::group::is_video(&cur);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.help_button(ui);
                if ui.button(tr!("Löschen")).on_hover_text(tr!("In den Papierkorb (Entf: ganze Gruppe, Umschalt+Entf: nur diese Datei)")).clicked() {
                    action = Some("delete");
                }
                if ui.button("fotoLib").on_hover_text(tr!("In fotoLib öffnen (Strg+B)")).clicked() {
                    action = Some("rating");
                }
                if video {
                    if ui.button(tr!("Standardplayer")).on_hover_text(tr!("Im Standardplayer von Windows öffnen")).clicked() {
                        action = Some("default_player");
                    }
                    if fotovideo::vlc_exe().is_some() && ui.button(tr!("Mit VLC öffnen")).clicked() {
                        action = Some("vlc");
                    }
                    if ui.button(tr!("Im Explorer")).clicked() {
                        shell::reveal(&cur);
                    }
                    if ui.selectable_label(self.show_info, tr!("Info")).on_hover_text("I").clicked() {
                        self.show_info = !self.show_info;
                    }
                    return;
                }
                if ui.button(tr!("Drucken")).on_hover_text(tr!("Strg+P")).clicked() {
                    action = Some("print");
                }
                if ui.button(tr!("Größe")).on_hover_text(tr!("Größe ändern (Strg+R)")).clicked() {
                    action = Some("resize");
                }
                if ui.button(tr!("Zuschneiden")).on_hover_text("C").clicked() {
                    action = Some("crop");
                }
                if ui.button(tr!("Im Explorer")).clicked() {
                    shell::reveal(&cur);
                }
                if ui.selectable_label(self.show_info, tr!("Info")).on_hover_text("I").clicked() {
                    self.show_info = !self.show_info;
                }
                let zoom_text = match (self.zoom, self.displayed(), self.view_rect) {
                    (Some(z), _, _) => tr!("{p} %", p = format!("{:.0}", z * ui.ctx().pixels_per_point() * 100.0)),
                    (None, Some((_, s)), Some(v)) => {
                        tr!("Einpassen {p} %", p = format!("{:.0}", fit_scale(v, s, ui.ctx().pixels_per_point()) * ui.ctx().pixels_per_point() * 100.0))
                    }
                    _ => String::new(),
                };
                if ui.button(zoom_text).on_hover_text(tr!("Einpassen (Strg+0) / 100 % (Strg+1), Zoom: Mausrad oder +/−, Bild wechseln: Strg+Mausrad")).clicked() {
                    if self.zoom.is_some() {
                        self.zoom = None;
                        self.pan = Vec2::ZERO;
                    } else {
                        self.zoom = Some(1.0 / ui.ctx().pixels_per_point());
                    }
                }
            });
        });
        if let Some(a) = after {
            self.request(a);
        }
        match action {
            Some("delete") => self.delete(true),
            Some("print") => self.print(),
            Some("resize") => self.open_resize(),
            Some("crop") => self.start_crop(),
            Some("vlc") => self.open_external(&cur, true),
            Some("default_player") => self.open_external(&cur, false),
            Some("rating") => self.open_in_rating(),
            _ => {}
        }
    }

    pub(super) fn top_bar_gallery(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button(tr!("Einzelbild")).on_hover_text("Enter").clicked() {
                self.open_single(self.gallery_sel);
            }
            let dir = self.dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default();
            ui.label(RichText::new(dir).strong());
            let videos = self.groups.iter().filter(|g| g.is_video()).count();
            let images = self.groups.len() - videos;
            let vids = trn!(videos, "{n} Video", "{n} Videos");
            let imgs = trn!(images, "{n} Bild", "{n} Bilder");
            let count = match (images, videos) {
                (_, 0) => imgs,
                (0, _) => vids,
                _ => format!("{imgs}, {vids}"),
            };
            ui.label(RichText::new(count).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.help_button(ui);
                if ui.button(tr!("Löschen")).on_hover_text(tr!("Ausgewählte Gruppe in den Papierkorb (Entf)")).clicked() {
                    self.delete(true);
                }
                ui.add(egui::Slider::new(&mut self.thumb_size, 80.0..=400.0).show_value(false)).on_hover_text(tr!("Miniaturgröße (+/−)"));
                if ui.button(tr!("Öffnen …")).on_hover_text(tr!("Strg+O")).clicked() {
                    self.open_dialog();
                }
            });
        });
    }

    pub(super) fn edit_bar(&mut self, ui: &mut egui::Ui) {
        let (Some(cur), Some(size)) = (self.current().map(Path::to_path_buf), self.displayed().map(|(_, s)| s)) else { return };
        let colors = fotoedit::Colors { accent: ACCENT, line: crate::theme::GOLD };
        if let Err(e) = self.editor.bar(ui, &cur, size, colors) {
            self.status(e, true);
        }
    }

    pub(super) fn empty_view(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 2.0 - 40.0);
            let text = if self.dir.is_some() && self.folder_loaded { tr!("Keine Bilder in diesem Ordner.") } else { tr!("Kein Bild geöffnet.") };
            ui.label(RichText::new(text).size(18.0).weak());
            ui.add_space(8.0);
            if ui.button(tr!("Bild öffnen … (Strg+O)")).clicked() {
                self.open_dialog();
            }
            ui.small(tr!("Oder eine Bilddatei ins Fenster ziehen."));
        });
    }

    /// Kontextmenü-Einträge für jede Datei.
    pub(super) fn common_menu_items(&mut self, ui: &mut egui::Ui, path: &Path) {
        self.rating_menu(ui);
        ui.separator();
        if !self.current_is_video() {
            if ui.button(tr!("Horizontal spiegeln")).on_hover_text(tr!("Links und rechts tauschen; danach speichern (als Kopie oder überschreiben)")).clicked() {
                self.flip(true);
                ui.close();
            }
            if ui.button(tr!("Vertikal spiegeln")).on_hover_text(tr!("Oben und unten tauschen; danach speichern (als Kopie oder überschreiben)")).clicked() {
                self.flip(false);
                ui.close();
            }
            if ui.button(tr!("Beschädigtes Bild reparieren")).on_hover_text(tr!("Versatz und Farbstich ab einer kaputten Stelle beheben (z. B. nach einer Datenrettung); JPEGs verlustfrei. Öffnet ein Fenster mit dem Ergebnis, dort lässt es sich auch von Hand nachstellen.")).clicked() {
                let ctx = ui.ctx().clone();
                self.repair(&ctx);
                ui.close();
            }
            ui.separator();
        }
        if ui.button(tr!("Im Explorer zeigen")).clicked() {
            shell::reveal(path);
            ui.close();
        }
        ui.separator();
        self.window_menu_items(ui);
        ui.separator();
        if ui.button(tr!("In den Papierkorb")).clicked() {
            self.delete(true);
            ui.close();
        }
    }

    pub(super) fn single_view(&mut self, ui: &mut egui::Ui) {
        if self.current_is_video() {
            let view = ui.max_rect();
            self.video_view(ui);
            self.edge_buttons(ui, view);
            return;
        }
        let ctx = ui.ctx().clone();
        let view = ui.max_rect();
        self.view_rect = Some(view);
        let resp = ui.allocate_rect(view, Sense::click_and_drag());
        self.drag_window(&ctx, &resp, self.zoom.is_none() && !self.editor.cropping());
        let painter = ui.painter_at(view);
        let ppp = ctx.pixels_per_point();

        let Some((tex_id, size)) = self.displayed().map(|(t, s)| (t.id(), s)) else {
            let cur = self.current().map(Path::to_path_buf);
            if let Some(err) = cur.as_ref().and_then(|c| self.errors.get(c)) {
                painter.text(view.center(), Align2::CENTER_CENTER, tr!("Bild kann nicht angezeigt werden:\n{err}", err), FontId::proportional(16.0), crate::theme::ERROR);
            } else {
                egui::Spinner::new().size(32.0).paint_at(ui, Rect::from_center_size(view.center(), vec2(32.0, 32.0)));
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            self.wheel_navigation(&ctx, &resp, true);
            self.edge_buttons(ui, view);
            return;
        };

        // Zoom: Mausrad (stufenlos) und Touchpad-Geste; Strg+Mausrad blättert stattdessen
        // (egui meldet Strg+Rad auch als Zoom – das hier nicht mitzählen)
        if !self.editor.cropping() {
            let (scroll, zd, ctrl_wheel) = ctx.input(|i| {
                let ctrl_wheel = i.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { modifiers, .. } if modifiers.ctrl || modifiers.command));
                (i.smooth_scroll_delta.y, i.zoom_delta(), ctrl_wheel)
            });
            let factor = (scroll * 0.0025).exp() * if ctrl_wheel { 1.0 } else { zd };
            if (factor - 1.0).abs() > 1e-4 && resp.hovered() {
                let at = ctx.input(|i| i.pointer.hover_pos());
                self.zoom_by(&ctx, factor, at);
            }
            if resp.double_clicked() {
                if self.zoom.is_some() {
                    self.zoom = None;
                    self.pan = Vec2::ZERO;
                } else {
                    let fit = fit_scale(view, size, ppp);
                    let target = 1.0 / ppp;
                    if target > fit + 1e-4 {
                        self.zoom_by(&ctx, target / fit, resp.interact_pointer_pos());
                    }
                }
            }
            if self.zoom.is_some() && resp.dragged() {
                self.pan += resp.drag_delta();
            }
            self.wheel_navigation(&ctx, &resp, true);
        }

        // Vorschau (Originalgröße unbekannt): immer einpassen, damit es beim
        // Nachladen des vollen Bildes nicht springt
        let fit = if self.displayed_full() { fit_scale(view, size, ppp) } else { fit_scale(view, size, 0.0) };
        let scale = self.zoom.unwrap_or(fit);
        let disp = vec2(size[0] as f32, size[1] as f32) * scale;
        // Verschieben begrenzen
        let max = ((disp - view.size()) / 2.0).max(Vec2::ZERO);
        self.pan = self.pan.clamp(-max, max);
        let img_rect = Rect::from_center_size(view.center() + self.pan, disp);
        // auf ganze Pixel ausrichten (scharf bei 100 %)
        let img_rect = Rect::from_min_size(
            pos2((img_rect.min.x * ppp).round() / ppp, (img_rect.min.y * ppp).round() / ppp),
            img_rect.size(),
        );
        fotoedit::paint_image_rotated(&painter, tex_id, img_rect, self.editor.angle());
        if self.zoom.is_some() && resp.hovered() {
            ctx.set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }

        if self.editor.cropping() {
            let colors = fotoedit::Colors { accent: ACCENT, line: crate::theme::GOLD };
            self.editor.overlay(ui, &resp, img_rect, size, colors);
        } else if let Some(cur) = self.current().map(Path::to_path_buf) {
            resp.context_menu(|ui| {
                self.new_window_item(ui, &cur);
                ui.separator();
                self.common_menu_items(ui, &cur);
            });
            self.edge_buttons(ui, view);
        }

        if self.show_info && !self.editor.cropping() {
            if let Some(cur) = self.current().map(Path::to_path_buf) {
                let mut line = self.info_for(&cur).line.clone();
                let dims = format!("{} × {}", size[0], size[1]);
                line = if line.is_empty() { dims } else { format!("{line}  ·  {dims}") };
                if self.fullscreen || self.minimal {
                    let n = self.groups.len();
                    let name = cur.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                    line = format!("{} / {n}  ·  {name}  ·  {line}", self.index + 1);
                }
                let galley = painter.layout_no_wrap(line, FontId::proportional(fotocore::theme::font::CAPTION), Color32::from_gray(230));
                let pos = pos2(view.left() + 10.0, view.bottom() - galley.size().y - 10.0);
                painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand(5.0), 4.0, Color32::from_black_alpha(150));
                painter.galley(pos, galley, Color32::WHITE);
            }
        }
    }

    /// Mausrad blättert: mit `ctrl_only` nur Strg+Mausrad (Bilder: das Rad allein zoomt),
    /// sonst jedes Rad (Videos).
    pub(super) fn wheel_navigation(&mut self, ctx: &egui::Context, resp: &egui::Response, ctrl_only: bool) {
        if !resp.hovered() || self.editor.cropping() {
            return;
        }
        let mut steps = 0i32;
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    if ctrl_only && !(modifiers.ctrl || modifiers.command) {
                        continue;
                    }
                    let d = match unit {
                        egui::MouseWheelUnit::Line => delta.y * 50.0,
                        egui::MouseWheelUnit::Page => delta.y * 200.0,
                        egui::MouseWheelUnit::Point => delta.y,
                    };
                    self.wheel_acc += d;
                    while self.wheel_acc >= 50.0 {
                        self.wheel_acc -= 50.0;
                        steps -= 1;
                    }
                    while self.wheel_acc <= -50.0 {
                        self.wheel_acc += 50.0;
                        steps += 1;
                    }
                }
            }
        });
        if steps != 0 && !self.groups.is_empty() {
            let target = (self.index as i32 + steps).clamp(0, self.groups.len() as i32 - 1) as usize;
            if target != self.index {
                self.request(After::Go(target));
            }
        }
    }

    pub(super) fn gallery_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let n = self.groups.len();
        let spacing = 8.0;
        let cell = vec2(self.thumb_size, self.thumb_size + 20.0);
        let avail_w = ui.available_width() - 16.0;
        let cols = (((avail_w + spacing) / (cell.x + spacing)).floor() as usize).max(1);
        self.gallery_cols = cols;
        let rows = n.div_ceil(cols);
        let row_h = cell.y + spacing;
        self.gallery_rows_visible = ((self.gallery_view_h / row_h).floor() as usize).max(1);

        let mut area = egui::ScrollArea::vertical().auto_shrink(false);
        if self.gallery_scroll_to {
            self.gallery_scroll_to = false;
            let row = self.gallery_sel / cols;
            let top = row as f32 * row_h;
            let mut off = self.gallery_offset;
            if top < off {
                off = top;
            } else if top + row_h > off + self.gallery_view_h {
                off = top + row_h - self.gallery_view_h;
            }
            if self.gallery_view_h == 0.0 {
                off = (top - 100.0).max(0.0);
            }
            if off != self.gallery_offset {
                area = area.vertical_scroll_offset(off);
            }
        }
        let mut open = None;
        let mut visible = 0..0;
        let left_pad = ((avail_w - (cols as f32 * (cell.x + spacing) - spacing)) / 2.0).max(0.0) + 8.0;
        let out = area.show_rows(ui, cell.y, rows, |ui, range| {
            ui.spacing_mut().item_spacing = vec2(spacing, spacing);
            visible = range.start * cols..(range.end * cols).min(n);
            for row in range {
                ui.horizontal(|ui| {
                    ui.add_space(left_pad - spacing);
                    for col in 0..cols {
                        let i = row * cols + col;
                        if i >= n {
                            break;
                        }
                        let (rect, resp) = ui.allocate_exact_size(cell, Sense::click());
                        let thumb_rect0 = Rect::from_min_size(rect.min, vec2(cell.x, cell.x));
                        let painter = ui.painter().clone();
                        let g = &self.groups[i];
                        let selected = i == self.gallery_sel;
                        if selected {
                            ui.painter().rect_filled(rect.expand(3.0), 4.0, ACCENT.gamma_multiply(0.45));
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect.expand(3.0), 4.0, Color32::from_white_alpha(12));
                        }
                        let thumb_rect = Rect::from_min_size(rect.min, vec2(cell.x, cell.x));
                        let key = g.primary().to_path_buf();
                        match self.thumbs.get(&key) {
                            Some(Some(t)) => {
                                let s = t.resolution_vec2();
                                let f = (thumb_rect.width() / s.x).min(thumb_rect.height() / s.y);
                                let r = Rect::from_center_size(thumb_rect.center(), s * f);
                                ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            }
                            Some(None) => {
                                ui.painter().text(thumb_rect.center(), Align2::CENTER_CENTER, ext_label(&key), FontId::proportional(20.0), Color32::GRAY);
                            }
                            None => {
                                ui.painter().rect_filled(thumb_rect.shrink(cell.x * 0.1), 4.0, Color32::from_white_alpha(8));
                                if self.thumb_requested.insert(key.clone()) {
                                    self.loader.want_thumb(key.clone());
                                }
                            }
                        }
                        if g.is_video() && matches!(self.thumbs.get(&key), Some(Some(_))) {
                            fotovideo::paint_video_badge(ui.painter(), thumb_rect, self.video_info.get(&key).and_then(|i| i.duration));
                        }
                        if g.files.len() > 1 {
                            let badge = g.formats();
                            let galley = ui.painter().layout_no_wrap(badge, FontId::proportional(fotocore::theme::font::SMALL), Color32::WHITE);
                            let pos = pos2(thumb_rect.right() - galley.size().x - 6.0, thumb_rect.top() + 4.0);
                            ui.painter().rect_filled(Rect::from_min_size(pos, galley.size()).expand(2.0), 3.0, Color32::from_black_alpha(170));
                            ui.painter().galley(pos, galley, Color32::WHITE);
                        }
                        self.paint_thumb_labels(&painter, i, thumb_rect0);
                        let g = &self.groups[i];
                        let name = egui::WidgetText::from(RichText::new(&g.stem).size(fotocore::theme::font::SMALL)).into_galley(
                            ui,
                            Some(egui::TextWrapMode::Truncate),
                            cell.x,
                            egui::TextStyle::Body,
                        );
                        let pos = pos2(rect.center().x - name.size().x / 2.0, thumb_rect.bottom() + 3.0);
                        ui.painter().galley(pos, name, Color32::from_gray(200));
                        if resp.clicked() {
                            self.gallery_sel = i;
                        }
                        if resp.double_clicked() {
                            open = Some(i);
                        }
                        if resp.secondary_clicked() {
                            self.gallery_sel = i;
                        }
                        if resp.middle_clicked() {
                            self.gallery_sel = i;
                            self.open_new_window(&key);
                        }
                        resp.context_menu(|ui| {
                            if ui.button(tr!("Öffnen")).clicked() {
                                open = Some(i);
                                ui.close();
                            }
                            self.new_window_item(ui, &key);
                            ui.separator();
                            if fotocore::group::is_video(&key) {
                                self.video_menu_items(ui, &key);
                            }
                            self.common_menu_items(ui, &key);
                        });
                    }
                });
            }
        });
        self.gallery_offset = out.state.clamped_offset().y;
        self.gallery_view_h = out.inner_rect.height();
        if let Some(i) = open {
            self.open_single(i);
        }
        // Speicher: Miniaturen weit außerhalb des sichtbaren Bereichs freigeben
        if self.thumbs.len() > 600 {
            let lo = visible.start.saturating_sub(300);
            let hi = (visible.end + 300).min(n);
            let keep: HashSet<PathBuf> = self.groups[lo..hi].iter().map(|g| g.primary().to_path_buf()).collect();
            let thumbs = &mut self.thumbs;
            let req = &mut self.thumb_requested;
            thumbs.retain(|k, _| {
                let k2 = keep.contains(k);
                if !k2 {
                    req.remove(k);
                }
                k2
            });
        }
        let _ = ctx;
    }

    pub(super) fn status_overlay(&mut self, ui: &mut egui::Ui) {
        let Some((text, t, err)) = &self.status else { return };
        let age = t.elapsed().as_secs_f32();
        let life = if *err { 8.0 } else { 3.0 };
        if age > life {
            self.status = None;
            return;
        }
        let view = ui.max_rect();
        let painter = ui.painter();
        let color = if *err { crate::theme::ERROR } else { Color32::WHITE };
        let galley = painter.layout(text.clone(), FontId::proportional(15.0), color, view.width() - 80.0);
        let pos = pos2(view.center().x - galley.size().x / 2.0, view.bottom() - galley.size().y - 50.0);
        painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand(10.0), 6.0, Color32::from_black_alpha(200));
        painter.galley(pos, galley, color);
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }

    /// Knopf „?“: Hilfefenster (auch F1), daneben das Menü „Einstellungen“.
    pub(super) fn help_button(&mut self, ui: &mut egui::Ui) {
        if ui.button("?").on_hover_text(tr!("Hilfe: Tastenkürzel, Handbuch, Versionen (F1)")).clicked() {
            if self.help.open {
                self.help.open = false;
            } else {
                self.help.open_tab(fotocore::help_window::Tab::Shortcuts);
            }
        }
        // Einstellungen: Sprache (gemeinsam mit fotoLib und fotoSync) und Fenster. Als Text,
        // weil die Schrift des Betrachters kein Zahnrad „⚙“ hat. Die Sprache als Liste zum
        // Anklicken: eine Auswahlbox im Menü schloss das Menü, bevor die Wahl ankam.
        let menu = ui.menu_button(tr!("Einstellungen"), |ui| {
            language_list(ui);
            ui.separator();
            self.window_menu_items(ui);
            ui.separator();
            if ui.button(tr!("Versionen und Updates")).clicked() {
                self.help.open_tab(fotocore::help_window::Tab::Versions);
                ui.close();
            }
        });
        // Testhilfe `FOTOVIEWER_TEST_SETTINGS`: Menü einmal öffnen (erscheint im nächsten Frame)
        if self.test_settings && self.started.elapsed() > Duration::from_secs(1) {
            self.test_settings = false;
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&menu.response));
        }
        menu.response.on_hover_text(tr!("Sprache der Oberfläche (für fotoLib, fotoSync und fotoViewer), Minimalansicht, immer im Vordergrund"));
        // Rechts neben der Hilfe: Hinweis auf Programm-Updates (nur wenn es etwas gibt)
        fotocore::ui_kit::update_hint(ui);
    }

    /// Handbuch im Hilfefenster öffnen.
    pub(super) fn open_manual(&mut self) {
        self.help.open_tab(fotocore::help_window::Tab::Manual);
    }

    /// Hilfefenster mit den Tastenkürzeln des Betrachters.
    ///
    /// Testhilfe `FOTOVIEWER_TEST_HELP=keys|manual|versions` (mit `FOTOVIEWER_SCREENSHOT`): öffnet
    /// das Hilfefenster nach 1 s auf diesem Reiter.
    pub(super) fn help_window(&mut self, ctx: &egui::Context) {
        if !self.help_tested && self.started.elapsed() > Duration::from_secs(1) {
            self.help_tested = true;
            use fotocore::help_window::Tab;
            match std::env::var("FOTOVIEWER_TEST_HELP").as_deref() {
                Ok("keys") => self.help.open_tab(Tab::Shortcuts),
                Ok("manual") => self.help.open_tab(Tab::Manual),
                Ok("versions") => self.help.open_tab(Tab::Versions),
                _ => {}
            }
        }
        let groups: [(&str, &[(&[&str], &str)]); 5] = [
            (
                tr!("Blättern"),
                &[
                    (&["→", "↓", tr!("Leertaste")], tr!("nächstes Bild")),
                    (&["←", "↑", tr!("Rücktaste")], tr!("vorheriges Bild")),
                    (&[tr!("Strg"), tr!("Rad")], tr!("nächstes / vorheriges Bild")),
                    (&[tr!("Pos1"), tr!("Ende")], tr!("erstes / letztes Bild")),
                    (&[tr!("Enter"), "G"], tr!("Galerie ↔ Einzelbild")),
                    (&[tr!("Strg"), tr!("Enter")], tr!("in neuem Fenster öffnen (Galerie auch: Mittelklick)")),
                    (&["Esc"], tr!("Vollbild oder Minimalansicht verlassen, sonst Galerie")),
                    (&["F11"], tr!("Vollbild")),
                    (&[tr!("Strg"), "M"], tr!("Minimalansicht: nur das Bild, ohne Leisten und Rahmen")),
                    (&[tr!("Strg"), "T"], tr!("Fenster immer im Vordergrund")),
                    (&["Tab", "R"], tr!("JPG ↔ RAF ↔ HIF derselben Aufnahme")),
                    (&["I"], tr!("Infozeile ein/aus")),
                ],
            ),
            (
                tr!("Zoom"),
                &[
                    (&[tr!("Rad")], tr!("zoomen")),
                    (&[tr!("Strg"), tr!("Rad")], tr!("Galerie: Miniaturgröße")),
                    (&["+", "−"], tr!("zoomen (Galerie: Miniaturgröße)")),
                    (&[tr!("Strg"), "0"], tr!("Einpassen")),
                    (&[tr!("Strg"), "1"], "100 %"),
                    (&[tr!("Doppelklick")], tr!("100 % ↔ Einpassen")),
                ],
            ),
            (
                tr!("Video"),
                &[
                    (&[tr!("Leertaste")], tr!("Abspielen / Pause")),
                    (&["."], tr!("ein Bild weiter")),
                    (&["⇧", "S"], tr!("Bild als JPEG speichern")),
                    (&[tr!("Rad"), "+", "−"], tr!("ins Video zoomen")),
                    (&["L", "M"], tr!("Wiederholen · Ton an/aus")),
                ],
            ),
            (
                tr!("Bewerten"),
                &[
                    (&["0", "–", "5"], tr!("Sterne setzen (0 = keine)")),
                    (&["P"], tr!("Pick an/aus")),
                    (&["X"], tr!("Ablehnen an/aus")),
                    (&["U"], tr!("Markierung entfernen")),
                    (&["D"], tr!("zum Löschen vormerken")),
                    (&[tr!("Strg"), "B"], tr!("in fotoLib öffnen")),
                ],
            ),
            (
                tr!("Bearbeiten und Dateien"),
                &[
                    (&["C"], tr!("Zuschneiden")),
                    (&[tr!("Strg"), "R"], tr!("Größe ändern")),
                    (&[tr!("Strg"), "S"], tr!("Speichern")),
                    (&[tr!("Strg"), "P"], tr!("Drucken")),
                    (&[tr!("Strg"), "O"], tr!("Datei öffnen")),
                    (&[tr!("Entf")], tr!("Aufnahme in den Papierkorb")),
                    (&["⇧", tr!("Entf")], tr!("nur diese Datei in den Papierkorb")),
                    (&["F1"], tr!("diese Hilfe")),
                ],
            ),
        ];
        self.help.show(ctx, &groups, &[]);
    }

    /// Beim ersten Start: Angebot, die Hilfe zu öffnen.
    pub(super) fn welcome_dialog(&mut self, ctx: &egui::Context) {
        if !self.welcome {
            return;
        }
        let mut choice = None;
        fotocore::ui_kit::dialog(ctx, "welcome", 420.0, false, |ui| {
            ui.heading(tr!("Willkommen bei fotoViewer"));
            ui.add_space(4.0);
            ui.label(tr!("Schneller Bildbetrachter: RAF, JPG und HIF gleichen Namens sind ein Eintrag, Videos laufen direkt im Fenster."));
            ui.add_space(4.0);
            ui.label(RichText::new(tr!("Die Hilfe zeigt alle Funktionen und Tasten. Später jederzeit mit F1 oder „?“.")).weak());
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(tr!("Hilfe öffnen")).clicked() {
                    choice = Some(true);
                }
                if ui.button(tr!("Später")).clicked() {
                    choice = Some(false);
                }
            });
        });
        if let Some(open) = choice {
            self.welcome = false;
            if open {
                self.open_manual();
            }
        }
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(after) = self.save_dialog {
            let can_overwrite = self.editor.can_overwrite();
            let permanent = can_overwrite && self.editor.overwrite_is_permanent();
            let overwrite_tip = self.editor.overwrite_hint();
            let ready = self.editor.ready();
            let mut choice = None;
            fotocore::ui_kit::dialog(ctx, "save", 380.0, false, |ui| {
                ui.heading(tr!("Änderungen speichern?"));
                ui.add_space(4.0);
                if !can_overwrite {
                    ui.label(tr!("Dieses Format kann nicht überschrieben werden; die Kopie wird als JPG gespeichert."));
                } else if permanent {
                    ui.colored_label(ui.visuals().warn_fg_color, tr!("Dieses Laufwerk hat keinen Papierkorb: „Speichern“ ersetzt das Original endgültig."));
                } else {
                    ui.label(tr!("„Speichern“ ersetzt das Original; die alte Fassung kommt in den Papierkorb."));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(ready && can_overwrite, egui::Button::new(RichText::new(tr!("Speichern")).strong())).on_hover_text(overwrite_tip).clicked() {
                        choice = Some(1);
                    }
                    if ui.add_enabled(ready, egui::Button::new(tr!("Als Kopie speichern"))).on_hover_text(tr!("Neue Datei …_bearbeitet, Original bleibt")).clicked() {
                        choice = Some(2);
                    }
                    if ui.add_enabled(ready, egui::Button::new(tr!("Speichern unter …"))).on_hover_text(tr!("Ordner, Name und Format wählen")).clicked() {
                        choice = Some(4);
                    }
                    if after != After::Nothing && ui.button(tr!("Verwerfen")).clicked() {
                        choice = Some(3);
                    }
                    if ui.button(tr!("Abbrechen")).clicked() {
                        choice = Some(0);
                    }
                });
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    choice = Some(0);
                }
            });
            match choice {
                Some(0) => self.save_dialog = None,
                Some(c) => {
                    self.save_dialog = None;
                    match c {
                        1 => self.save(true),
                        2 => self.save(false),
                        4 => {
                            if let Err(e) = self.editor.save_as_dialog() {
                                self.status(e, true);
                            }
                        }
                        _ => self.editor.discard(),
                    }
                    if !self.editor.edited() {
                        self.perform(after);
                    }
                }
                None => {}
            }
        }

        if let Some(dlg) = &mut self.resize {
            let mut result: Option<bool> = None;
            fotocore::ui_kit::dialog(ctx, "resize", 340.0, false, |ui| {
                ui.heading(tr!("Größe ändern"));
                ui.label(RichText::new(tr!("Aktuell: {w} × {h} px", w = dlg.orig[0], h = dlg.orig[1])).weak());
                ui.add_space(6.0);
                let ratio = dlg.orig[0] as f64 / dlg.orig[1] as f64;
                egui::Grid::new("rs").num_columns(2).show(ui, |ui| {
                    ui.label(tr!("Breite:"));
                    if ui.add(egui::DragValue::new(&mut dlg.w).range(1..=65000).suffix(" px")).changed() && dlg.keep {
                        dlg.h = ((dlg.w as f64 / ratio).round() as u32).max(1);
                    }
                    ui.end_row();
                    ui.label(tr!("Höhe:"));
                    if ui.add(egui::DragValue::new(&mut dlg.h).range(1..=65000).suffix(" px")).changed() && dlg.keep {
                        dlg.w = ((dlg.h as f64 * ratio).round() as u32).max(1);
                    }
                    ui.end_row();
                });
                if ui.checkbox(&mut dlg.keep, tr!("Seitenverhältnis beibehalten")).changed() && dlg.keep {
                    dlg.h = ((dlg.w as f64 / ratio).round() as u32).max(1);
                }
                ui.horizontal_wrapped(|ui| {
                    for p in [25u32, 50, 75] {
                        if ui.button(format!("{p} %")).clicked() {
                            dlg.w = (dlg.orig[0] * p / 100).max(1);
                            dlg.h = (dlg.orig[1] * p / 100).max(1);
                            dlg.keep = true;
                        }
                    }
                    for edge in [1920u32, 2560, 3840] {
                        if ui.button(format!("{edge} px")).on_hover_text(tr!("Lange Kante")).clicked() {
                            let f = edge as f64 / dlg.orig[0].max(dlg.orig[1]) as f64;
                            dlg.w = ((dlg.orig[0] as f64 * f).round() as u32).max(1);
                            dlg.h = ((dlg.orig[1] as f64 * f).round() as u32).max(1);
                            dlg.keep = true;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new(tr!("Übernehmen")).strong()).clicked() {
                        result = Some(true);
                    }
                    if ui.button(tr!("Abbrechen")).clicked() {
                        result = Some(false);
                    }
                });
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    result = Some(false);
                }
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                    result = Some(true);
                }
            });
            match result {
                Some(true) => {
                    let (w, h) = (dlg.w, dlg.h);
                    let changed = [w, h] != dlg.orig;
                    self.resize = None;
                    if changed {
                        self.start_edit(Op::Resize { w, h }, tr!("Größe {w}×{h}", w, h));
                    }
                }
                Some(false) => self.resize = None,
                None => {}
            }
        }
    }
}

/// Neues Zuschnitt-Rechteck beim Ziehen (normierte Koordinaten).
/// `an` = Seitenverhältnis in normierten Einheiten (Breite/Höhe).
/// Bild um `angle` Grad (im Uhrzeigersinn) um die Mitte von `rect` gedreht zeichnen.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_from_sidecar() {
        let dir = std::env::temp_dir().join(format!("fotoviewer_rating_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let xmp = |attrs: &str| {
            format!(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" {attrs}/></rdf:RDF></x:xmpmeta>"#)
        };
        std::fs::write(dir.join("a.xmp"), xmp(r#"xmp:Rating="4""#)).unwrap();
        std::fs::write(dir.join("b.JPG.xmp"), xmp(r#"xmp:Rating="-1""#)).unwrap();
        assert_eq!(read_labels(&dir.join("a.RAF")).map(|l| l.rating), Some(4));
        assert_eq!(read_labels(&dir.join("b.JPG")).map(|l| l.pick), Some(fotocore::xmp::Pick::Rejected));
        assert!(read_labels(&dir.join("c.JPG")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Sprachwahl als Liste zum Anklicken (für Menüs; gespeichert für alle drei Programme).
fn language_list(ui: &mut egui::Ui) {
    use fotocore::i18n::{self, Choice};
    // Absichtlich zweisprachig, damit man die Auswahl in jeder Sprache findet
    ui.label("Sprache / Language");
    let cur = i18n::choice();
    for ch in Choice::ALL {
        if ui.radio(cur == ch, ch.label()).clicked() && ch != cur {
            // Schlägt das Speichern fehl, gilt die Wahl trotzdem bis zum Beenden
            let _ = i18n::set_choice(ch);
            ui.ctx().request_repaint();
        }
    }
    if i18n::forced().is_some() {
        ui.label(tr!("Hinweis: Die Umgebungsvariable FOTO_LANG legt die Sprache gerade fest."));
    }
}
