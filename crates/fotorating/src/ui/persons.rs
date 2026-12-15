//! Fenster „Personen“ und Stand der Gesichtersuche je Ordner (für die Seitenleiste).

use std::time::{Duration, Instant};

use eframe::egui;
use fotocore::library::Library;
use fotocore::tr;

use crate::db::Source;

use super::{App, Mode, Filter};

impl App {
    /// Fenster „Personen“ und seine Wünsche (Foto zeigen, Fotos einer Person zeigen).
    pub(super) fn ui_faces(&mut self, ctx: &egui::Context) {
        let folder = match &self.source {
            Some(Source::Folder(p)) => Some(p.clone()),
            _ => None,
        };
        self.faces.tick(ctx, folder.as_deref());
        // Rückweg zu „Personen“ gilt nur, solange man im Einzelbild (oder Vergleich) bleibt
        if !matches!(self.mode, Mode::Loupe | Mode::Compare) {
            self.loupe_from_persons = false;
        }
        if self.faces.sel_person().is_some() && self.faces.sel_person() != self.settings.last_person {
            self.settings.last_person = self.faces.sel_person();
            self.settings.save();
        }
        if self.faces.sure_threshold != self.settings.sure_threshold {
            self.settings.sure_threshold = self.faces.sure_threshold;
            self.settings.save();
        }
        if self.faces.person_order != self.settings.person_order {
            self.settings.person_order = self.faces.person_order;
            self.settings.save();
        }
        if self.faces.take_open() {
            if self.mode == Mode::Compare {
                self.leave_compare();
            }
            self.mode = Mode::Persons;
        }
        if self.faces.take_changed() {
            self.face_cache.clear();
            self.face_scan_dirty = true;
        }
        if let Some((text, err)) = self.faces.take_scan_done() {
            self.face_scan_dirty = true;
            self.face_scan_at = None; // Ergebnis gleich zeigen
            if self.mode != Mode::Persons {
                self.set_status(tr!("Gesichtersuche: {text}", text), err);
            }
        }
        self.poll_face_scan(ctx);
        for a in std::mem::take(&mut self.face_actions) {
            match a {
                crate::faces::Action::OpenPhoto(p) => {
                    self.pending_select = Some(p.clone());
                    self.try_select();
                    if self.pending_select.is_some()
                        && let Some(dir) = p.parent()
                    {
                        self.open(Source::Folder(dir.to_path_buf()));
                    }
                    self.mode = Mode::Loupe;
                    self.loupe_from_persons = true;
                    self.set_status(tr!("Esc oder Enter: zurück zu Personen"), false);
                }
                crate::faces::Action::ShowPerson(id) => {
                    // ohne Suche/Bewertungsfilter: wirklich alle Fotos der Person
                    self.source = None;
                    self.query = Default::default();
                    self.filter = Filter::All;
                    self.open(Source::Person(id));
                    self.mode = Mode::Grid;
                }
                crate::faces::Action::ShowMonth(month) => {
                    // wie ein Klick im Zeitstrahl der Statistik: ganze Library, Datumsfilter
                    let query = fotocore::album::Query { date_from: month.clone(), date_to: month, ..Default::default() };
                    self.jump_to_search(super::stats::Jump { query, labels: fotocore::album::LabelFilter::All });
                }
            }
        }
    }

    /// Stand der Gesichtersuche je Ordner im Hintergrund (neu) berechnen, höchstens alle 20 s;
    /// fertige Ergebnisse übernehmen.
    fn poll_face_scan(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.face_scan_rx {
            match rx.try_recv() {
                Ok((map, unnamed)) => {
                    self.face_scan = map;
                    self.unnamed = unnamed;
                    self.face_scan_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.face_scan_rx = None,
            }
        }
        if !self.face_scan_dirty || self.face_scan_at.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
            return;
        }
        self.face_scan_dirty = false;
        self.face_scan_at = Some(Instant::now());
        let (tx, rx) = std::sync::mpsc::channel();
        self.face_scan_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("face-scan-status".into()).spawn(move || {
            let t = Instant::now();
            let res = Library::open_default().and_then(|lib| Ok((fotocore::faces::scan_status(&lib, fotofaces::MODEL_ID)?, fotocore::faces::unnamed_per_group(&lib)?)));
            match res {
                Ok((direct, unnamed)) => {
                    log::debug!("Gesichtersuche je Ordner: {} Ordner, {} Aufnahmen mit unbekannten Gesichtern in {:?}", direct.len(), unnamed.len(), t.elapsed());
                    let _ = tx.send((fotocore::faces::scan_status_recursive(&direct), unnamed));
                    ctx.request_repaint();
                }
                Err(e) => log::warn!("Stand der Gesichtersuche: {e:#}"),
            }
        });
    }
}

/// Text für den Tooltip einer Ordnerzeile zur Gesichtersuche.
pub(super) fn face_scan_text(s: Option<(u32, u32)>) -> String {
    match s {
        Some((total, done)) if total > 0 && done >= total => tr!("Gesichter: alle {total} Aufnahmen untersucht", total),
        Some((total, done)) if total > 0 && done > 0 => tr!("Gesichter: {done} von {total} Aufnahmen untersucht", done, total),
        Some((total, _)) if total > 0 => tr!("Gesichter: noch nicht untersucht").to_string(),
        _ => String::new(),
    }
}
