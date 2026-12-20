//! Bearbeiten in der Galerie: mehrere markierte Fotos auf einmal drehen, spiegeln oder
//! reparieren (Kontextmenü „Bearbeiten“ in der Rasteransicht). Zuschneiden und
//! Horizont-Werkzeug brauchen das einzelne Bild und öffnen es in der Lupe.
//!
//! Ablauf: Rückfrage mit Zusammenfassung (wie viele Dateien, Original ersetzen – alte Fassung
//! in den Papierkorb – oder als Kopie), dann Arbeit im Hintergrund mit Fortschritt und
//! Abbrechen, am Ende das Ergebnis. Die Logik steckt in `fotoedit::batch`.
//!
//! Reparieren öffnet stattdessen das Fenster „Bild reparieren“ (`repair_win`).
//!
//! Screenshot-Hook: `FOTORATING_BATCH_EDIT_SHOT=<png>` öffnet die Rückfrage „Drehen“
//! für die ersten Fotos der Ansicht, speichert ein Bildschirmfoto und beendet das Programm.
//! Ändert nichts.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, RichText};
use fotocore::theme::{font, space};
use fotocore::ui_kit::Status;
use fotocore::{tr, trn};
use fotoedit::batch::{BatchOp, Outcome};

use super::photo_edit::EditAction;
use super::{App, Mode};
use crate::style as st;

pub(super) struct BatchEdit {
    files: Vec<PathBuf>,
    op: BatchOp,
    overwrite: bool,
    stage: Stage,
}

enum Stage {
    Setup,
    Running { progress: Arc<Mutex<(usize, String)>>, cancel: Arc<AtomicBool>, rx: mpsc::Receiver<Report> },
    Done(Report),
}

#[derive(Default)]
struct Report {
    saved: Vec<PathBuf>,
    intact: usize,
    skipped: usize,
    errors: Vec<String>,
    cancelled: bool,
}

fn op_title(op: BatchOp, n: usize) -> String {
    match op {
        BatchOp::Rotate(1) => trn!(n, "{n} Foto 90° rechts drehen", "{n} Fotos 90° rechts drehen"),
        BatchOp::Rotate(_) => trn!(n, "{n} Foto 90° links drehen", "{n} Fotos 90° links drehen"),
        BatchOp::Flip(true) => trn!(n, "{n} Foto horizontal spiegeln", "{n} Fotos horizontal spiegeln"),
        BatchOp::Flip(false) => trn!(n, "{n} Foto vertikal spiegeln", "{n} Fotos vertikal spiegeln"),
        BatchOp::Repair => trn!(n, "{n} Foto auf Schäden prüfen und reparieren", "{n} Fotos auf Schäden prüfen und reparieren"),
    }
}

impl App {
    /// Untermenü „Bearbeiten“ in der Rasteransicht (wirkt auf die Auswahl).
    pub(super) fn batch_edit_menu(&mut self, ui: &mut egui::Ui, targets: &[usize]) {
        let busy = self.batch_edit.is_some();
        ui.menu_button(tr!("Bearbeiten"), |ui| {
            ui.set_min_width(220.0);
            let mut op = None;
            if targets.len() == 1 {
                // Zuschneiden und Horizont nur am einzelnen Bild: in der Lupe öffnen
                let mut single = None;
                if ui.button(tr!("Zuschneiden und ausrichten")).clicked() {
                    single = Some(EditAction::Crop);
                }
                if ui.button(tr!("Horizont gerade richten")).clicked() {
                    single = Some(EditAction::Level);
                }
                if let Some(a) = single {
                    self.mode = Mode::Loupe;
                    self.photo_edit(a);
                    ui.close();
                    return;
                }
                ui.separator();
            }
            for (text, o) in [
                (tr!("90° links drehen"), BatchOp::Rotate(3)),
                (tr!("90° rechts drehen"), BatchOp::Rotate(1)),
                (tr!("Horizontal spiegeln"), BatchOp::Flip(true)),
                (tr!("Vertikal spiegeln"), BatchOp::Flip(false)),
            ] {
                if ui.add_enabled(!busy, egui::Button::new(text)).clicked() {
                    op = Some(o);
                }
            }
            ui.separator();
            let text = if targets.len() > 1 { tr!("Beschädigte Bilder reparieren") } else { tr!("Beschädigtes Bild reparieren") };
            if ui
                .add_enabled(!busy, egui::Button::new(text))
                .on_hover_text(tr!("Versatz und Farbstich ab einer kaputten Stelle beheben (z. B. nach einer Datenrettung); JPEGs verlustfrei. Heile Fotos bleiben unverändert."))
                .clicked()
            {
                op = Some(BatchOp::Repair);
            }
            if let Some(o) = op {
                if o == BatchOp::Repair {
                    // Reparieren im eigenen Fenster: zeigt jedes Foto, Nachstellen von Hand
                    let ctx = ui.ctx().clone();
                    self.open_repair(&ctx, targets);
                } else {
                    self.open_batch_edit(targets, o);
                }
                ui.close();
            }
        });
    }

    /// Rückfrage für `op` auf den Aufnahmen `targets` öffnen (bearbeitet wird die angezeigte
    /// Datei jeder Aufnahme; Videos bleiben weg).
    pub(super) fn open_batch_edit(&mut self, targets: &[usize], op: BatchOp) {
        let files: Vec<PathBuf> = targets
            .iter()
            .filter_map(|&i| self.display_path(i))
            .filter(|p| !matches!(fotocore::group::kind_of(p), Some(fotocore::group::Kind::Video)))
            .collect();
        if files.is_empty() {
            return self.set_status(tr!("Keine Fotos zum Bearbeiten ausgewählt"), true);
        }
        // Reparieren schreibt nur, wo etwas kaputt ist: Original ersetzen ist dort der Normalfall
        self.batch_edit = Some(BatchEdit { files, op, overwrite: op == BatchOp::Repair, stage: Stage::Setup });
    }

    fn start_batch_edit(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.batch_edit else { return };
        let progress = Arc::new(Mutex::new((0usize, String::new())));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (files, op, overwrite) = (d.files.clone(), d.op, d.overwrite);
        let (p, c, ctx) = (progress.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut r = Report::default();
            for (i, f) in files.iter().enumerate() {
                if c.load(Ordering::Relaxed) {
                    r.cancelled = true;
                    break;
                }
                let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                *p.lock().unwrap_or_else(|e| e.into_inner()) = (i, name.clone());
                ctx.request_repaint();
                match fotoedit::batch::apply_file(f, op, overwrite) {
                    Ok(Outcome::Saved(dest)) => r.saved.push(dest),
                    Ok(Outcome::Intact) => r.intact += 1,
                    Ok(Outcome::Skipped) => r.skipped += 1,
                    Err(e) => {
                        log::warn!("Bearbeiten von {}: {e:#}", f.display());
                        r.errors.push(format!("{name}: {e:#}"));
                    }
                }
            }
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        d.stage = Stage::Running { progress, cancel, rx };
    }

    /// Fertig: geänderte und neue Dateien neu laden und in die Library aufnehmen.
    fn finish_batch_edit(&mut self, saved: &[PathBuf]) {
        for dest in saved {
            self.tex.forget(dest);
            self.infos.remove(dest);
            let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let meta = fotocore::meta::read(dest, false);
            if let Err(e) = self.lib.upsert_file(dest, &meta, &name, None) {
                log::warn!("Bearbeitete Datei in die Library aufnehmen: {e:#}");
            }
        }
        if !saved.is_empty() {
            self.reload_groups(None);
        }
    }

    pub(super) fn ui_batch_edit(&mut self, ctx: &egui::Context) {
        self.run_batch_edit_shot(ctx);
        let Some(d) = &mut self.batch_edit else { return };
        let mut fresh = None;
        if let Stage::Running { rx, .. } = &d.stage
            && let Ok(r) = rx.try_recv()
        {
            fresh = Some(r.saved.clone());
            d.stage = Stage::Done(r);
        }
        if matches!(d.stage, Stage::Running { .. }) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut close = false;
        let mut start = false;
        let n = d.files.len();
        fotocore::ui_kit::dialog(ctx, "batch-edit", 520.0, false, |ui| {
            ui.label(RichText::new(op_title(d.op, n)).font(st::semibold(font::TITLE)));
            ui.add_space(space::M);
            match &d.stage {
                Stage::Setup => {
                    if d.op == BatchOp::Repair {
                        ui.label(RichText::new(tr!("Jedes Foto wird auf Bruchstellen geprüft; heile Fotos bleiben unverändert. JPEGs werden verlustfrei repariert.")).color(st::MUTED));
                        ui.add_space(space::S);
                    }
                    let raws = d.files.iter().filter(|f| !fotoedit::ops::can_overwrite(f)).count();
                    ui.radio_value(&mut d.overwrite, true, tr!("Original ersetzen (die alte Fassung kommt in den Papierkorb)"));
                    ui.radio_value(&mut d.overwrite, false, tr!("Als Kopie neben dem Original speichern (…_bearbeitet)"));
                    if d.overwrite && raws > 0 {
                        ui.add_space(space::XS);
                        ui.label(RichText::new(trn!(raws, "{n} Datei (RAW/HEIF) lässt sich nicht überschreiben und wird übersprungen.", "{n} Dateien (RAW/HEIF) lassen sich nicht überschreiben und werden übersprungen.")).color(st::WARNING));
                    }
                    let permanent = d.overwrite && d.files.iter().any(|f| fotoedit::ops::can_overwrite(f) && fotoedit::ops::overwrite_is_permanent(f));
                    if permanent {
                        ui.add_space(space::XS);
                        ui.label(RichText::new(tr!("Achtung: Das Laufwerk hat keinen Papierkorb – die alten Fassungen gehen endgültig verloren.")).color(st::REJECT));
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(tr!("Starten")).strong()).clicked() {
                            start = true;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                }
                Stage::Running { progress, cancel, .. } => {
                    let (i, name) = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    ui.add(egui::ProgressBar::new(i as f32 / n.max(1) as f32).text(tr!("{done} von {total}", done = i, total = n)));
                    ui.add_space(space::XS);
                    ui.label(RichText::new(name).color(st::MUTED));
                    ui.add_space(space::M);
                    if ui
                        .add_enabled(!cancel.load(Ordering::Relaxed), egui::Button::new(tr!("Abbrechen")))
                        .on_hover_text(tr!("Schon bearbeitete Fotos bleiben gespeichert, das gerade begonnene wird fertig"))
                        .clicked()
                    {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                Stage::Done(r) => {
                    let ok = r.errors.is_empty() && !r.cancelled;
                    let head = if r.cancelled { tr!("Abgebrochen.") } else if ok { tr!("Fertig.") } else { tr!("Fertig, mit Fehlern.") };
                    ui.label(RichText::new(head).strong().color(if ok { st::PICK } else if r.errors.is_empty() { st::WARNING } else { st::REJECT }));
                    ui.add_space(space::XS);
                    let saved = r.saved.len();
                    ui.label(if d.overwrite {
                        trn!(saved, "{n} Foto gespeichert (alte Fassung im Papierkorb).", "{n} Fotos gespeichert (alte Fassungen im Papierkorb).")
                    } else {
                        trn!(saved, "{n} Kopie gespeichert.", "{n} Kopien gespeichert.")
                    });
                    if r.intact > 0 {
                        ui.label(trn!(r.intact, "{n} Foto ist heil und blieb unverändert.", "{n} Fotos sind heil und blieben unverändert."));
                    }
                    if r.skipped > 0 {
                        ui.label(trn!(r.skipped, "{n} Datei übersprungen (Format lässt sich nicht überschreiben).", "{n} Dateien übersprungen (Format lässt sich nicht überschreiben)."));
                    }
                    if !r.errors.is_empty() {
                        ui.add_space(space::S);
                        let lines: Vec<(Status, String)> = r.errors.iter().map(|e| (Status::Error, e.clone())).collect();
                        fotocore::ui_kit::log_lines(ui, "batch-edit-errors", &lines, 180.0);
                    }
                    ui.add_space(space::M);
                    if ui.button(RichText::new(tr!("Schließen")).strong()).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                }
            }
        });
        if let Some(saved) = fresh {
            self.finish_batch_edit(&saved);
        }
        if start {
            self.start_batch_edit(ctx);
        }
        if close {
            self.batch_edit = None;
        }
    }

    /// Test: `FOTORATING_BATCH_EDIT_SHOT=<png>` – siehe Modul-Doku. Ändert nichts.
    fn run_batch_edit_shot(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::AtomicU32;
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<Instant>> = Mutex::new(None);
        let Some(png) = std::env::var_os("FOTORATING_BATCH_EDIT_SHOT") else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        match STEP.load(Ordering::SeqCst) {
            0 if t > 2.5 => {
                let targets: Vec<usize> = self.view.iter().take(3).copied().collect();
                self.open_batch_edit(&targets, BatchOp::Rotate(1));
                *at = Some(Instant::now());
                STEP.store(1, Ordering::SeqCst);
            }
            1 if t > 1.0 => {
                super::settings_win::shot(ctx, PathBuf::from(png));
                *at = Some(Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
