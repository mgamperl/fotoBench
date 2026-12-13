//! Gesichtserkennung je Ordner aus- und einschalten (Kontextmenü eines Ordners).
//!
//! Ausschalten fragt nach, was mit schon erkannten Gesichtern passiert: **behalten** lässt
//! Gesichtsrahmen und Personennamen in den Sidecars (z. B. für Lightroom), **löschen** entfernt
//! sie dort im Hintergrund ([`fotocore::xmp_faces::strip_group`]). In beiden Fällen verschwinden
//! die Gesichter aus Library und Personenansicht, und der Ordner wird nicht mehr untersucht –
//! als wäre er nie gescannt worden ([`fotocore::faces::exclude_folder`]). Einschalten nimmt
//! den Ordner wieder auf und startet die Gesichtersuche dort, die auch die Sidecar-Namen
//! wieder einliest.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use eframe::egui::{self, Key, RichText};
use fotocore::library::Library;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

/// Rückfrage „Gesichtserkennung ausschalten?“
pub(super) struct FaceOff {
    folder: PathBuf,
    /// Gesichter in der Library darunter: alle, mit Namen
    total: i64,
    named: i64,
}

/// Laufendes Entfernen aus den Sidecars: Ergebnis (Aufnahmen, Fehler)
pub(super) type FaceStrip = Receiver<(usize, Vec<String>)>;

impl App {
    /// Ordner mit ausgeschalteter Gesichtserkennung (zwischengespeichert).
    fn face_excluded(&mut self) -> &[PathBuf] {
        if self.face_excluded.is_none() {
            self.face_excluded = Some(fotocore::faces::excluded_folders(&self.lib).unwrap_or_else(|e| {
                log::warn!("Ordner ohne Gesichtserkennung: {e:#}");
                Vec::new()
            }));
        }
        self.face_excluded.as_deref().unwrap_or_default()
    }

    /// Einträge im Ordnermenü: Gesichter suchen bzw. Erkennung aus-/einschalten.
    pub(super) fn face_folder_menu(&mut self, ui: &mut egui::Ui, path: &Path) {
        let off = fotocore::faces::excluded_by(self.face_excluded(), path).cloned();
        match off {
            None => {
                if ui.button(tr!("Gesichter in diesem Ordner suchen")).on_hover_text(tr!("Mit Unterordnern, im Hintergrund – Fortschritt unten in der Statusleiste")).clicked() {
                    self.faces.scan_folder(path);
                    ui.close();
                }
                if ui
                    .button(tr!("Gesichtserkennung ausschalten …"))
                    .on_hover_text(tr!("In diesem Ordner und seinen Unterordnern keine Gesichter mehr suchen und anzeigen, z. B. für Fotos von Fremden oder Motive ohne Personen"))
                    .clicked()
                {
                    let (total, named) = fotocore::faces::count_in_folder(&self.lib, path).unwrap_or_default();
                    self.face_off = Some(FaceOff { folder: path.to_path_buf(), total, named });
                    ui.close();
                }
            }
            Some(by) => {
                let hint = if by.as_path() == path {
                    tr!("Gesichtserkennung ist hier ausgeschaltet. Einschalten sucht wieder Gesichter und liest Namen aus den Sidecars ein.").to_string()
                } else {
                    tr!("Ausgeschaltet über den Ordner {folder} – schaltet ihn samt Unterordnern wieder ein.", folder = by.display())
                };
                if ui.button(tr!("Gesichtserkennung einschalten")).on_hover_text(hint).clicked() {
                    self.face_include(&by);
                    ui.close();
                }
            }
        }
    }

    fn face_include(&mut self, folder: &Path) {
        match fotocore::faces::include_folder(&self.lib, folder) {
            Ok(_) => {
                self.face_excluded = None;
                self.face_scan_dirty = true;
                self.faces.scan_folder(folder);
                self.set_status(tr!("Gesichtserkennung wieder an – Gesichtersuche läuft"), false);
            }
            Err(e) => self.set_status(tr!("Gesichtserkennung einschalten: {e}", e = format!("{e:#}")), true),
        }
    }

    /// Rückfrage zeichnen und das Entfernen aus den Sidecars verfolgen (jeden Frame).
    pub(super) fn ui_face_off(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.face_strip {
            match rx.try_recv() {
                Ok((n, errors)) => {
                    self.face_strip = None;
                    if errors.is_empty() {
                        self.set_status(trn!(n, "Gesichter aus {n} Sidecar entfernt", "Gesichter aus {n} Sidecars entfernt"), false);
                    } else {
                        let first = errors[0].clone();
                        self.set_status(tr!("Gesichter aus Sidecars entfernen: {n} Fehler, z. B. {first}", n = errors.len(), first), true);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(250)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.face_strip = None,
            }
        }
        let Some(d) = &self.face_off else { return };
        let mut action = 0; // 1 = behalten, 2 = löschen, 3 = abbrechen
        fotocore::ui_kit::dialog(ctx, "face-off-dialog", 500.0, false, |ui| {
            ui.label(RichText::new(tr!("Gesichtserkennung ausschalten?")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(d.folder.display().to_string()).color(st::MUTED));
            ui.add_space(space::M);
            ui.label(tr!(
                "fotoLib sucht in diesem Ordner und seinen Unterordnern keine Gesichter mehr. In der Personenansicht und der Library erscheinen seine Gesichter nicht mehr – als wäre er nie untersucht worden."
            ));
            if d.total > 0 {
                ui.add_space(space::S);
                let found = trn!(d.total, "Bisher erkannt: {n} Gesicht", "Bisher erkannt: {n} Gesichter");
                let named = trn!(d.named, "{n} davon mit Namen.", "{n} davon mit Namen.");
                ui.label(RichText::new(format!("{found}, {named}")).strong());
            }
            if d.named > 0 {
                ui.add_space(space::XS);
                ui.label(tr!("Namen und Gesichtsrahmen stehen auch in den Sidecars (XMP) der Fotos. Sollen sie dort bleiben?"));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if d.named > 0 {
                    if ui
                        .button(RichText::new(tr!("Ausschalten, in Sidecars behalten")).strong())
                        .on_hover_text(tr!("Gesichtsrahmen und Personennamen bleiben in den Sidecars, z. B. für Lightroom. Schaltest du die Erkennung wieder ein, liest fotoLib sie wieder ein."))
                        .clicked()
                    {
                        action = 1;
                    }
                    if ui
                        .button(RichText::new(tr!("Ausschalten, aus Sidecars löschen")).color(st::REJECT))
                        .on_hover_text(tr!("Entfernt Gesichtsrahmen und Personen-Stichwörter aus den Sidecars dieser Fotos. Bewertungen, andere Stichwörter und die Fotos selbst bleiben unverändert."))
                        .clicked()
                    {
                        action = 2;
                    }
                } else if ui.button(RichText::new(tr!("Ausschalten")).strong()).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 3;
                }
            });
        });
        match action {
            1 | 2 => self.run_face_off(action == 2),
            3 => self.face_off = None,
            _ => {}
        }
    }

    fn run_face_off(&mut self, strip: bool) {
        let Some(d) = self.face_off.take() else { return };
        let named = match fotocore::faces::exclude_folder(&self.lib, &d.folder) {
            Ok(n) => n,
            Err(e) => {
                self.set_status(tr!("Gesichtserkennung ausschalten: {e}", e = format!("{e:#}")), true);
                return;
            }
        };
        self.face_excluded = None;
        self.face_scan_dirty = true;
        self.face_cache.clear();
        self.faces.reload_all();
        let name = d.folder.file_name().map_or_else(|| d.folder.display().to_string(), |n| n.to_string_lossy().to_string());
        if !strip || named.is_empty() {
            self.set_status(tr!("Gesichtserkennung in „{name}“ ausgeschaltet", name), false);
            return;
        }
        // Sidecars im Hintergrund bereinigen (können viele sein)
        let (tx, rx) = std::sync::mpsc::channel();
        self.face_strip = Some(rx);
        let n = named.len();
        let spawned = std::thread::Builder::new().name("face-strip".into()).spawn(move || {
            let mut errors = Vec::new();
            match Library::open_default() {
                Ok(lib) => {
                    for (folder, stem) in &named {
                        if let Err(e) = fotocore::xmp_faces::strip_group(&lib, folder, stem) {
                            log::error!("{}: Gesichter entfernen: {e:#}", folder.join(stem).display());
                            errors.push(format!("{stem}: {e:#}"));
                        }
                    }
                }
                Err(e) => errors.push(format!("{e:#}")),
            }
            let _ = tx.send((named.len(), errors));
        });
        if let Err(e) = spawned {
            self.face_strip = None;
            self.set_status(tr!("Gesichter aus Sidecars entfernen: {e}", e = e.to_string()), true);
            return;
        }
        self.set_status(trn!(n, "Gesichtserkennung aus – Gesichter werden aus {n} Sidecar entfernt …", "Gesichtserkennung aus – Gesichter werden aus {n} Sidecars entfernt …"), false);
    }
}
