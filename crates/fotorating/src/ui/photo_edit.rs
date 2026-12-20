//! Kleine Bearbeitung im Einzelbild: zuschneiden, Horizont gerade richten, drehen, spiegeln,
//! beschädigte Bilder reparieren und speichern (gemeinsamer Baustein `fotoedit`, wie im fotoViewer).
//!
//! Ablauf: K bzw. das Kontextmenü „Bearbeiten“ beginnt die Bearbeitung des angezeigten
//! Fotos. Solange sie läuft, zeigt die Lupe das Foto eingepasst mit Rahmen bzw. das
//! Ergebnis, darüber die Bearbeitungsleiste. Gespeichert wird wahlweise über das Original
//! (die alte Fassung kommt in den Papierkorb), als Kopie `<name>_bearbeitet.<ext>` neben dem
//! Original oder unter frei gewähltem Namen („Speichern unter …“). Wer mit
//! ungespeicherten Änderungen wegblättert, die Ansicht wechselt oder fotoLib schließt,
//! bekommt eine Rückfrage.
//!
//! Screenshot-Hook `FOTORATING_EDIT_SHOTS=<ordner>` (mit `--folder` auf Testfotos):
//! Zuschneiden mit 3° Drehung (`edit_crop.png`), Horizont-Werkzeug (`edit_level.png`),
//! Ergebnis mit Leiste (`edit_result.png`), Rückfrage (`edit_ask.png`); speichert nichts.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Align2, FontId, Key, Modifiers, Rect, RichText, Sense, Vec2};
use fotocore::theme::{font, space};
use fotocore::tr;

use crate::loader::Level;
use crate::style as st;

use super::{loupe, App, Mode, GOLD};

/// Was eine Bearbeitung beginnt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EditAction {
    Crop,
    Level,
    Rotate(u8),
    Flip(bool),
    /// Beschädigte Stelle reparieren (Versatz und Farbstich)
    Repair,
}

/// Offene Rückfrage „Änderungen speichern?“.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EditAsk {
    /// Danach fotoLib schließen
    pub quit: bool,
}

fn colors() -> fotoedit::Colors {
    fotoedit::Colors { accent: st::ACCENT, line: GOLD }
}

impl App {
    /// Datei, die eine neue Bearbeitung beträfe: das angezeigte Foto im Einzelbild (kein Video).
    fn edit_target(&self) -> Option<PathBuf> {
        if self.mode != Mode::Loupe || self.current_video().is_some() {
            return None;
        }
        self.display_path(self.current_idx()?)
    }

    /// Läuft gerade eine Bearbeitung des angezeigten Fotos?
    pub(super) fn editing_here(&self) -> bool {
        (self.editor.edited() || self.editor.cropping()) && self.edit_path.is_some() && self.edit_path == self.edit_target()
    }

    /// Bildgröße in Pixeln für Rahmen und Seitenverhältnis.
    fn edit_size(&mut self, path: &Path) -> Option<[usize; 2]> {
        if let Some((_, s)) = self.editor.texture() {
            return Some(s);
        }
        if let Some(i) = self.infos.get(path) {
            return Some([i.size[0] as usize, i.size[1] as usize]);
        }
        self.tex.best(path, Level::Full).map(|(t, _)| t.resolution())
    }

    /// Bearbeitung beginnen bzw. fortsetzen (Kontextmenü, Tasten).
    pub(super) fn photo_edit(&mut self, action: EditAction) {
        let Some(path) = self.edit_target() else { return };
        if self.edit_path.as_ref() != Some(&path) {
            if self.editor.has_changes() {
                self.edit_ask.get_or_insert_default();
                return;
            }
            self.editor.discard();
        }
        self.edit_path = Some(path.clone());
        match action {
            EditAction::Crop => self.editor.start_crop(),
            EditAction::Level => self.editor.start_leveling(),
            EditAction::Rotate(q) => self.editor.rotate90(&path, q),
            EditAction::Flip(h) => self.editor.flip(&path, h),
            EditAction::Repair => self.editor.repair(&path),
        }
    }

    /// Pro Frame: Ergebnisse abholen; beim Verlassen des Fotos nachfragen bzw. aufräumen.
    pub(super) fn edit_guard(&mut self, ctx: &egui::Context) {
        for ev in self.editor.poll(ctx) {
            match ev {
                fotoedit::Event::Edited => {}
                fotoedit::Event::Saved { dest, overwritten } => {
                    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    if overwritten {
                        self.set_status(tr!("Gespeichert: {name} (die alte Fassung liegt im Papierkorb)", name), false);
                    } else {
                        self.set_status(tr!("Gespeichert als {name}", name), false);
                    }
                    // Neue Datei bzw. geändertes Original: Bilder und Infos neu laden, in die
                    // Library aufnehmen (Größe, Datum; eine Kopie ist eine eigene Aufnahme)
                    self.tex.forget(&dest);
                    self.infos.remove(&dest);
                    let meta = fotocore::meta::read(&dest, false);
                    match self.lib.upsert_file(&dest, &meta, &name, None) {
                        Ok(_) => self.reload_groups(None),
                        Err(e) => log::warn!("Kopie in die Library aufnehmen: {e:#}"),
                    }
                    if self.edit_quit {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                fotoedit::Event::Error(e) => {
                    self.edit_quit = false;
                    self.set_status(e, true);
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.editor.has_changes() && !self.edit_quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.edit_ask = Some(EditAsk { quit: true });
        }
        if (self.editor.edited() || self.editor.cropping()) && !self.editing_here() {
            self.editor.cancel_crop();
            if self.editor.has_changes() {
                self.edit_ask.get_or_insert_default();
            } else if self.edit_ask.is_none() {
                self.editor.discard();
                self.edit_path = None;
            }
        }
    }

    /// Tasten der Bearbeitung. `true` = verbraucht, die übrigen Tasten ruhen.
    pub(super) fn photo_edit_keys(&mut self, ctx: &egui::Context) -> bool {
        if self.edit_ask.is_some() {
            return true;
        }
        if self.mode != Mode::Loupe {
            return false;
        }
        if self.editing_here() && self.editor.cropping() {
            let path = self.edit_path.clone();
            match (path, self.edit_path.clone().and_then(|p| self.edit_size(&p))) {
                (Some(p), Some(size)) => {
                    self.editor.keys(ctx, &p, size);
                }
                _ => self.editor.cancel_crop(),
            }
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::K)) {
            self.photo_edit(EditAction::Crop);
            return true;
        }
        if self.editing_here() && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            if self.editor.has_changes() {
                self.edit_ask = Some(EditAsk::default());
            }
            return true;
        }
        false
    }

    /// Bearbeitungsleiste über dem Bild.
    pub(super) fn ui_edit_bar(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.edit_path.clone() else { return };
        let Some(size) = self.edit_size(&path) else { return };
        if let Err(e) = self.editor.bar(ui, &path, size, colors()) {
            self.set_status(e, true);
        }
    }

    /// Lupe während der Bearbeitung: Foto bzw. Ergebnis eingepasst, beim Zuschneiden gedreht
    /// mit Rahmen.
    pub(super) fn edit_loupe(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, loupe::bg_color(self.settings.image_bg));
        let Some(path) = self.edit_path.clone() else { return };
        let resp = ui.interact(rect, ui.scope_id().with("fotoedit"), Sense::click_and_drag());
        let shown = match self.editor.texture() {
            Some((t, s)) => Some((t.id(), s)),
            None => {
                self.want_info(&path, 950);
                self.want_image(&path, Level::Screen, 900);
                self.want_image(&path, Level::Full, 1000);
                let tex = self.tex.best(&path, Level::Full).map(|(t, _)| t.id());
                tex.zip(self.edit_size(&path))
            }
        };
        let Some((tex, size)) = shown else {
            painter.text(rect.center(), Align2::CENTER_CENTER, tr!("lädt …"), FontId::proportional(font::HEADING), st::MUTED);
            return;
        };
        let avail = rect.shrink(space::L);
        let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
        let fit = (avail.width() / w).min(avail.height() / h);
        let img_rect = Rect::from_center_size(rect.center(), Vec2::new(w * fit, h * fit));
        fotoedit::paint_image_rotated(&painter, tex, img_rect, self.editor.angle());
        if self.editor.busy() {
            egui::Spinner::new().size(32.0).paint_at(ui, Rect::from_center_size(rect.center(), Vec2::splat(32.0)));
        }
        if self.editor.cropping() {
            self.editor.overlay(ui, &resp, img_rect, size, colors());
        } else {
            resp.context_menu(|ui| self.photo_menu(ui));
        }
    }

    /// Untermenü „Bearbeiten“ im Kontextmenü des Einzelbilds.
    pub(super) fn edit_menu(&mut self, ui: &mut egui::Ui) {
        if self.edit_target().is_none() {
            return;
        }
        let busy = self.editor.busy();
        ui.menu_button(tr!("Bearbeiten"), |ui| {
            ui.set_min_width(220.0);
            let mut act = None;
            let item = |ui: &mut egui::Ui, text: &str, key: &str| ui.add_enabled(!busy, egui::Button::new(text).shortcut_text(key)).clicked();
            if item(ui, tr!("Zuschneiden und ausrichten"), "K") {
                act = Some(EditAction::Crop);
            }
            if item(ui, tr!("Horizont gerade richten"), "") {
                act = Some(EditAction::Level);
            }
            ui.separator();
            if item(ui, tr!("90° links drehen"), "") {
                act = Some(EditAction::Rotate(3));
            }
            if item(ui, tr!("90° rechts drehen"), "") {
                act = Some(EditAction::Rotate(1));
            }
            if item(ui, tr!("Horizontal spiegeln"), "") {
                act = Some(EditAction::Flip(true));
            }
            if item(ui, tr!("Vertikal spiegeln"), "") {
                act = Some(EditAction::Flip(false));
            }
            ui.separator();
            if ui
                .add_enabled(!busy, egui::Button::new(tr!("Beschädigtes Bild reparieren")))
                .on_hover_text(tr!("Versatz und Farbstich ab einer kaputten Stelle beheben (z. B. nach einer Datenrettung); JPEGs verlustfrei. Öffnet ein Fenster mit dem Ergebnis, dort lässt es sich auch von Hand nachstellen."))
                .clicked()
            {
                act = Some(EditAction::Repair);
            }
            ui.separator();
            ui.label(RichText::new(tr!("Speichern: Original ersetzen, als Kopie oder unter neuem Namen")).small().color(st::MUTED));
            if act == Some(EditAction::Repair) {
                // eigenes Fenster mit Standard- und erweiterter Reparatur
                let ctx = ui.ctx().clone();
                if let Some(i) = self.current_idx() {
                    self.open_repair(&ctx, &[i]);
                }
                ui.close();
            } else if let Some(a) = act {
                self.photo_edit(a);
                ui.close();
            }
        });
    }

    /// Rückfrage „Änderungen speichern?“.
    pub(super) fn ui_edit_ask(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.edit_ask else { return };
        let name = self.editor.source().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let ready = self.editor.ready();
        let busy = self.editor.busy();
        let here = self.editing_here();
        let can_overwrite = self.editor.can_overwrite();
        let permanent = can_overwrite && self.editor.overwrite_is_permanent();
        let overwrite_tip = self.editor.overwrite_hint();
        let mut choice = None;
        fotocore::ui_kit::dialog(ctx, "fotoedit-save", 420.0, false, |ui| {
            ui.heading(tr!("Änderungen speichern?"));
            ui.add_space(space::XS);
            ui.label(tr!("„{name}“ wurde bearbeitet.", name));
            if !can_overwrite {
                ui.label(tr!("Dieses Format kann nicht überschrieben werden; die Kopie wird als JPG gespeichert."));
            } else if permanent {
                ui.colored_label(st::WARNING, tr!("Dieses Laufwerk hat keinen Papierkorb: „Speichern“ ersetzt das Original endgültig."));
            } else {
                ui.label(RichText::new(tr!("„Speichern“ ersetzt das Original; die alte Fassung kommt in den Papierkorb.")).color(st::MUTED));
            }
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("Die Bearbeitung rechnet noch."));
                });
            }
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                if ui.add_enabled(ready && can_overwrite, egui::Button::new(RichText::new(tr!("Speichern")).strong())).on_hover_text(overwrite_tip).clicked() {
                    choice = Some(3);
                }
                if ui.add_enabled(ready, egui::Button::new(tr!("Als Kopie speichern"))).on_hover_text(tr!("Neue Datei …_bearbeitet, Original bleibt")).clicked() {
                    choice = Some(1);
                }
                if ui.add_enabled(ready, egui::Button::new(tr!("Speichern unter …"))).on_hover_text(tr!("Ordner, Name und Format wählen")).clicked() {
                    choice = Some(4);
                }
                if ui.button(tr!("Verwerfen")).clicked() {
                    choice = Some(2);
                }
                if here && ui.button(tr!("Abbrechen")).clicked() {
                    choice = Some(0);
                }
            });
            if here && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                choice = Some(0);
            }
        });
        match choice {
            Some(0) => self.edit_ask = None,
            Some(c @ (1 | 3 | 4)) => {
                let res = match c {
                    1 => self.editor.save(false),
                    3 => self.editor.save(true),
                    _ => self.editor.save_as_dialog(),
                };
                // „Speichern unter“ abgebrochen: Bearbeitung und Rückfrage bleiben
                if self.editor.edited() && res.is_ok() {
                    return;
                }
                self.edit_ask = None;
                self.edit_path = None;
                self.edit_quit = ask.quit && res.is_ok();
                if let Err(e) = res {
                    self.set_status(e, true);
                }
            }
            Some(_) => {
                self.edit_ask = None;
                self.edit_path = None;
                self.editor.discard();
                if ask.quit {
                    self.edit_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            None => {}
        }
    }

    /// Screenshot-Hook `FOTORATING_EDIT_SHOTS` (siehe Modul-Doku).
    pub(super) fn run_edit_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_EDIT_SHOTS").map(PathBuf::from) else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        let shot = |name: &str| {
            let path = dir.join(name);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
            });
        };
        let step = STEP.load(Ordering::SeqCst);
        let next = |at: &mut Option<std::time::Instant>| {
            *at = Some(std::time::Instant::now());
            STEP.store(step + 1, Ordering::SeqCst);
        };
        match step {
            0 if t > 3.0 => {
                let _ = std::fs::create_dir_all(&dir);
                if self.current_idx().is_some() {
                    self.mode = Mode::Loupe;
                }
                next(&mut at);
            }
            1 if t > 2.0 => {
                self.photo_edit(EditAction::Crop);
                if let Some(size) = self.edit_path.clone().and_then(|p| self.edit_size(&p)) {
                    self.editor.set_angle(3.0, size);
                }
                next(&mut at);
            }
            2 if t > 1.5 => {
                shot("edit_crop.png");
                next(&mut at);
            }
            3 if t > 1.0 => {
                self.editor.cancel_crop();
                self.photo_edit(EditAction::Level);
                next(&mut at);
            }
            4 if t > 1.0 => {
                shot("edit_level.png");
                next(&mut at);
            }
            5 if t > 1.0 => {
                self.editor.cancel_crop();
                self.photo_edit(EditAction::Rotate(1));
                next(&mut at);
            }
            6 if t > 4.0 => {
                shot("edit_result.png");
                next(&mut at);
            }
            7 if t > 1.0 => {
                self.edit_ask = Some(EditAsk::default());
                next(&mut at);
            }
            8 if t > 1.0 => {
                shot("edit_ask.png");
                next(&mut at);
            }
            9 if t > 1.5 => {
                // nichts speichern
                self.edit_ask = None;
                self.editor.discard();
                self.edit_path = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                next(&mut at);
            }
            _ => {}
        }
    }
}
