//! „Vorgemerkte jetzt löschen“: zum Löschen vorgemerkte Aufnahmen der aktuellen Ansicht
//! (bzw. der Auswahl) samt Sidecars in den Papierkorb verschieben – nur in der Oberfläche,
//! nie über MCP. Die eigentliche Arbeit macht [`crate::purge`] im Hintergrund.

use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Key, RichText};
use fotocore::library::Library;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use crate::purge::{self, Item, Outcome, Summary};
use crate::style as st;

pub(super) struct PurgeDialog {
    items: Vec<Item>,
    summary: Summary,
    /// Überschrift und Unterzeile
    title: String,
    subtitle: String,
    /// läuft im Hintergrund vor dem Löschen (z. B. Bewertungen der Duplikate übertragen)
    before: Option<BeforePurge>,
}

/// Arbeit vor dem Löschen, mit offener Library: darf Aufnahmen aus der Liste nehmen (z. B.
/// nicht bestätigte Duplikate) und meldet Fortschritt (erledigt, gesamt). Rückgabe: Hinweise
/// (Pfad, Grund), die im Ergebnis bei den Fehlern erscheinen.
pub(super) type BeforePurge = Box<dyn FnOnce(&Library, &mut Vec<Item>, &dyn Fn(usize, usize)) -> Vec<(std::path::PathBuf, String)> + Send>;

pub(super) enum PurgeMsg {
    /// Prüfung vor dem Löschen (erledigt, gesamt)
    Check(usize, usize),
    Progress(usize, usize),
    Done(Outcome),
}

pub(super) struct PurgeJob {
    rx: Receiver<PurgeMsg>,
    /// noch in der Prüfung vor dem Löschen
    checking: bool,
    done: usize,
    total: usize,
}

/// Ergebnis mit Fehlern (bleibt offen, bis es geschlossen wird).
pub(super) struct PurgeReport {
    outcome: Outcome,
}

impl App {
    /// Indizes (in `groups`) der vorgemerkten Aufnahmen, auf die die Aktion wirkt: die
    /// Auswahl (ab zwei Aufnahmen), sonst alle sichtbaren. Ausgeblendete Ordner und
    /// Alben bleiben unangetastet (außer bei „Ausgeblendete anzeigen“).
    pub(super) fn marked_for_purge(&self) -> (Vec<usize>, bool) {
        let from_selection = self.selected.len() >= 2;
        let revealed = fotocore::hidden::revealed();
        let v = self
            .view
            .iter()
            .copied()
            .filter(|i| !from_selection || self.selected.contains(i))
            .filter(|&i| {
                self.groups.get(i).is_some_and(|g| {
                    g.labels.to_delete && (revealed || !g.members.iter().any(|m| self.hidden.file_hidden(&m.path)))
                })
            })
            .collect();
        (v, from_selection)
    }

    /// Bestätigungsdialog öffnen (nichts wird ohne Bestätigung gelöscht).
    pub(super) fn ask_purge(&mut self) {
        if self.purge_job.is_some() {
            return;
        }
        let (idx, from_selection) = self.marked_for_purge();
        if idx.is_empty() {
            self.set_status(if from_selection { tr!("In der Auswahl ist nichts zum Löschen vorgemerkt") } else { tr!("Hier ist nichts zum Löschen vorgemerkt") }, false);
            return;
        }
        let items: Vec<Item> = idx.iter().filter_map(|&i| self.groups.get(i)).map(Item::of).collect();
        let summary = purge::summarize(&items, purge::method_for);
        let subtitle = if from_selection { tr!("Vorgemerkte Aufnahmen in der Auswahl") } else { tr!("Alle vorgemerkten Aufnahmen in der aktuellen Ansicht") };
        self.purge_dialog = Some(PurgeDialog { items, summary, title: tr!("Vorgemerkte jetzt löschen?").into(), subtitle: subtitle.into(), before: None });
    }

    /// Bestätigungsdialog für beliebige Aufnahmen (z. B. Duplikate).
    pub(super) fn ask_purge_items(&mut self, items: Vec<Item>, title: &str, subtitle: String, before: Option<BeforePurge>) {
        if self.purge_job.is_some() || items.is_empty() {
            return;
        }
        let summary = purge::summarize(&items, purge::method_for);
        self.purge_dialog = Some(PurgeDialog { items, summary, title: title.into(), subtitle, before });
    }

    pub(super) fn ui_purge(&mut self, ctx: &egui::Context) {
        self.ui_purge_dialog(ctx);
        self.poll_purge(ctx);
        self.ui_purge_report(ctx);
    }

    fn ui_purge_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.purge_dialog else { return };
        let s = &d.summary;
        let mut action = 0; // 1 = löschen, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "purge-dialog", 500.0, false, |ui| {
            ui.label(RichText::new(&d.title).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(&d.subtitle).color(st::MUTED));
            ui.add_space(space::M);
            let groups = trn!(s.groups, "{n} Aufnahme", "{n} Aufnahmen");
            let files = s.media + s.sidecars;
            ui.label(tr!(
                "{groups} mit {files} ({media} Bild-/Videodateien, {sidecars}) werden gelöscht und aus fotoLib entfernt – samt Bewertungen, Stichwörtern, Gesichtern und Albumeinträgen.",
                groups,
                files = trn!(files, "{n} Datei", "{n} Dateien"),
                media = s.media,
                sidecars = trn!(s.sidecars, "{n} Sidecar", "{n} Sidecars"),
            ));
            ui.add_space(space::XS);
            let free = fotocore::size_text(s.bytes);
            let free_text = if s.permanent == 0 {
                tr!("Dadurch werden {free} frei, sobald der Papierkorb geleert ist.", free)
            } else if s.permanent == files {
                tr!("Dadurch werden {free} frei.", free)
            } else {
                tr!("Dadurch werden {free} frei (der Anteil im Papierkorb erst, wenn er geleert ist).", free)
            };
            ui.label(RichText::new(free_text).strong());
            ui.add_space(space::XS);
            if s.permanent == 0 {
                ui.label(RichText::new(tr!("Die Dateien kommen in den Windows-Papierkorb und lassen sich von dort wiederherstellen.")).strong());
            } else {
                let drives = s.permanent_drives.join(", ");
                let text = if s.permanent == files {
                    tr!("Achtung: {drives} hat keinen Papierkorb – alle {files} Dateien werden endgültig gelöscht!", drives, files)
                } else {
                    tr!(
                        "Achtung: {n} von {files} Dateien liegen auf {drives} ohne Papierkorb und werden endgültig gelöscht! Die übrigen kommen in den Papierkorb.",
                        n = s.permanent,
                        files,
                        drives
                    )
                };
                ui.label(RichText::new(text).strong().color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let label = if s.permanent == 0 { tr!("In den Papierkorb") } else { tr!("Löschen") };
                if ui.button(RichText::new(label).strong().color(st::REJECT)).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.start_purge(ctx),
            2 => {
                self.purge_dialog = None;
                self.dups_purge_cancelled();
            }
            _ => {}
        }
    }

    pub(super) fn start_purge(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.purge_dialog.take() else { return };
        let before = d.before.take();
        let (tx, rx) = mpsc::channel();
        let total = d.items.len();
        let ctx2 = ctx.clone();
        log::info!("Vorgemerkte löschen: {} Aufnahmen, {} Dateien", total, d.summary.media + d.summary.sidecars);
        let writes = self.writer.pending();
        std::thread::spawn(move || {
            // Erst warten, bis alle Markierungen in die Sidecars geschrieben sind – sonst
            // entstehen Sidecars neu, nachdem ihre Fotos gelöscht wurden
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while writes.load(std::sync::atomic::Ordering::SeqCst) > 0 && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let out = match Library::open_default() {
                Ok(lib) => {
                    let mut items = std::mem::take(&mut d.items);
                    let notes = match before {
                        Some(f) => {
                            let tx3 = tx.clone();
                            let c3 = ctx2.clone();
                            f(&lib, &mut items, &move |n, t| {
                                let _ = tx3.send(PurgeMsg::Check(n, t));
                                c3.request_repaint();
                            })
                        }
                        None => Vec::new(),
                    };
                    let mut counts = (0, 0);
                    let mut remove = |files: &[std::path::PathBuf]| purge::remove_files(files, &mut counts);
                    let tx2 = tx.clone();
                    let c2 = ctx2.clone();
                    let mut out = purge::run(&lib, &items, &mut remove, |n, t| {
                        let _ = tx2.send(PurgeMsg::Progress(n, t));
                        c2.request_repaint();
                    });
                    (out.trashed, out.permanent) = counts;
                    out.errors.extend(notes);
                    out
                }
                Err(e) => Outcome { errors: vec![(Default::default(), tr!("Library öffnen: {e}", e = format!("{e:#}")))], ..Default::default() },
            };
            let _ = tx.send(PurgeMsg::Done(out));
            ctx2.request_repaint();
        });
        self.purge_job = Some(PurgeJob { rx, checking: false, done: 0, total });
    }

    fn poll_purge(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.purge_job else { return };
        let mut finished = None;
        while let Ok(m) = job.rx.try_recv() {
            match m {
                PurgeMsg::Check(n, t) => (job.checking, job.done, job.total) = (true, n, t),
                PurgeMsg::Progress(n, t) => (job.checking, job.done, job.total) = (false, n, t),
                PurgeMsg::Done(o) => finished = Some(o),
            }
        }
        if let Some(o) = finished {
            self.purge_job = None;
            self.after_purge(o);
            return;
        }
        let (checking, done, total) = (job.checking, job.done, job.total);
        fotocore::ui_kit::dialog(ctx, "purge-progress", 360.0, false, |ui| {
            let title = if checking { tr!("Prüfe, ob die Kopien byte-gleich sind …") } else { tr!("Lösche vorgemerkte Aufnahmen …") };
            ui.label(RichText::new(title).font(st::semibold(font::BODY)));
            ui.add_space(space::XS);
            ui.add(egui::ProgressBar::new(if total > 0 { done as f32 / total as f32 } else { 0.0 }).text(format!("{done} / {total}")));
        });
    }

    fn after_purge(&mut self, o: Outcome) {
        self.dups_after_purge();
        for (p, e) in &o.errors {
            log::warn!("Löschen: {}: {e}", p.display());
        }
        log::info!("Gelöscht: {} Aufnahmen, {} Dateien, {} ({} Papierkorb, {} endgültig), {} Fehler", o.groups, o.files, fotocore::size_text(o.bytes), o.trashed, o.permanent, o.errors.len());
        self.reload_sources();
        self.reload_albums();
        self.faces.reload_all();
        self.face_cache.clear();
        self.reload_groups(None);
        let mut text = trn!(o.groups, "{n} Aufnahme gelöscht, {free} frei", "{n} Aufnahmen gelöscht, {free} frei", free = fotocore::size_text(o.bytes));
        if o.permanent == 0 {
            text.push_str(tr!(" (Papierkorb)"));
        } else if o.trashed == 0 {
            text.push_str(tr!(" (endgültig)"));
        } else {
            text.push_str(&tr!(" ({trashed} Dateien im Papierkorb, {permanent} endgültig)", trashed = o.trashed, permanent = o.permanent));
        }
        if o.errors.is_empty() {
            self.set_status(text, false);
        } else {
            self.set_status(tr!("{text} – {n} Fehler", text, n = o.errors.len()), true);
            self.purge_report = Some(PurgeReport { outcome: o });
        }
    }

    fn ui_purge_report(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.purge_report else { return };
        let mut close = false;
        fotocore::ui_kit::dialog(ctx, "purge-report", 560.0, false, |ui| {
            ui.label(RichText::new(tr!("Nicht alles wurde gelöscht")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(tr!(
                "{groups} Aufnahmen gelöscht. Bei {errors} Dateien gab es Fehler – betroffene Aufnahmen bleiben vorgemerkt in fotoLib.",
                groups = r.outcome.groups,
                errors = r.outcome.errors.len()
            ));
            ui.add_space(space::S);
            let lines: Vec<_> = r.outcome.errors.iter().map(|(p, e)| (fotocore::ui_kit::Status::Error, format!("{}: {e}", p.display()))).collect();
            fotocore::ui_kit::log_lines(ui, "purge-errors", &lines, 260.0);
            ui.add_space(space::M);
            if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
            }
        });
        if close {
            self.purge_report = None;
        }
    }
}
