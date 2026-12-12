//! Album in einen Ordner exportieren (Kontextmenü eines Albums): Optionen, Zusammenfassung
//! vor dem Start, Kopieren im Hintergrund mit Fortschritt und Abbrechen, Ergebnis.
//! Die Logik steckt in `fotocore::export`; kopiert wird nur, die Originale bleiben unverändert.
//!
//! Screenshot-Hook: `FOTORATING_EXPORT_SHOT=<ordner>` (siehe [`App::run_export_shots`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, RichText};
use fotocore::export::{self, Existing, Formats, Options, Plan, Progress, Report, Role, Shot};
use fotocore::size_text;
use fotocore::theme::{font, space};
use fotocore::ui_kit::Status;
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

pub(super) struct ExportDialog {
    name: String,
    shots: Arc<Vec<Shot>>,
    target: String,
    opts: Options,
    /// Planung läuft im Hintergrund (Dateigrößen lesen kann auf NAS dauern)
    plan: Option<Result<Plan, String>>,
    plan_rx: Option<mpsc::Receiver<(u64, Result<Plan, String>)>>,
    plan_gen: u64,
    stage: Stage,
}

enum Stage {
    Setup,
    Running { progress: Arc<Mutex<Progress>>, cancel: Arc<AtomicBool>, rx: mpsc::Receiver<Report> },
    Done(Report),
}

impl ExportDialog {
    /// Planung neu anstoßen (nach jeder Änderung an Ziel oder Optionen).
    fn replan(&mut self, ctx: &egui::Context) {
        self.plan_gen += 1;
        let target = PathBuf::from(self.target.trim());
        if self.target.trim().is_empty() {
            self.plan = None;
            self.plan_rx = None;
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (shots, opts, generation, ctx) = (self.shots.clone(), self.opts, self.plan_gen, ctx.clone());
        std::thread::spawn(move || {
            let r = export::plan(&shots, &target, &opts).map_err(|e| format!("{e:#}"));
            let _ = tx.send((generation, r));
            ctx.request_repaint();
        });
        self.plan_rx = Some(rx);
    }

    fn poll_plan(&mut self) {
        let Some(rx) = &self.plan_rx else { return };
        while let Ok((generation, r)) = rx.try_recv() {
            if generation == self.plan_gen {
                self.plan = Some(r);
                self.plan_rx = None;
                return;
            }
        }
    }

    fn planning(&self) -> bool {
        self.plan_rx.is_some()
    }
}

impl App {
    /// Export-Dialog für ein Album öffnen (Aufnahmen wie in der Ansicht sichtbar).
    pub(super) fn open_export(&mut self, ctx: &egui::Context, album_id: i64) {
        let album = match fotocore::album::get(&self.lib.conn, album_id) {
            Ok(Some(a)) => a,
            Ok(None) => return self.set_status(tr!("Album nicht gefunden"), true),
            Err(e) => return self.set_status(tr!("Album lesen: {e}", e = format!("{e:#}")), true),
        };
        let shots = match export::album_shots(&self.lib.conn, &album, fotocore::hidden::revealed(), fotocore::nsfw::hidden()) {
            Ok(s) => s,
            Err(e) => return self.set_status(tr!("Album lesen: {e}", e = format!("{e:#}")), true),
        };
        if shots.is_empty() {
            return self.set_status(tr!("Album „{name}“ ist leer", name = album.name), false);
        }
        let mut d = ExportDialog {
            name: album.name,
            shots: Arc::new(shots),
            target: self.settings.export_dir.clone(),
            opts: self.settings.export,
            plan: None,
            plan_rx: None,
            plan_gen: 0,
            stage: Stage::Setup,
        };
        d.replan(ctx);
        self.export = Some(d);
    }

    pub(super) fn ui_export(&mut self, ctx: &egui::Context) {
        self.run_export_shots(ctx);
        let Some(d) = &mut self.export else { return };
        d.poll_plan();
        if let Stage::Running { rx, .. } = &d.stage
            && let Ok(r) = rx.try_recv()
        {
            d.stage = Stage::Done(r);
        }
        if d.planning() || matches!(d.stage, Stage::Running { .. }) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut close = false;
        let mut start = false;
        let mut changed = false;
        fotocore::ui_kit::dialog_sized(ctx, "album-export", egui::vec2(620.0, 540.0), |ui| {
            ui.label(RichText::new(tr!("Album „{name}“ exportieren", name = d.name)).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(
                RichText::new(tr!("{shots} · die Dateien werden kopiert, die Originale bleiben unverändert.", shots = trn!(d.shots.len(), "{n} Aufnahme", "{n} Aufnahmen")))
                    .color(st::MUTED),
            );
            ui.add_space(space::M);
            match &d.stage {
                Stage::Setup => {
                    let mut pick = false;
                    egui::Grid::new(egui::Id::unique("export-grid")).num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
                        ui.label(tr!("Zielordner"));
                        ui.horizontal(|ui| {
                            let w = (ui.available_width() - 90.0).max(160.0);
                            if ui.add(egui::TextEdit::singleline(&mut d.target).desired_width(w).hint_text(tr!("Ordner wählen …"))).lost_focus() {
                                changed = true;
                            }
                            pick = ui.button(tr!("Wählen …")).on_hover_text(tr!("Zielordner auswählen; er darf leer sein oder schon Dateien enthalten")).clicked();
                        });
                        ui.end_row();

                        ui.label(tr!("Formate"));
                        ui.horizontal_wrapped(|ui| {
                            for f in Formats::CHOICES {
                                if ui.radio_value(&mut d.opts.formats, f, f.label()).on_hover_text(f.hint()).changed() {
                                    changed = true;
                                }
                            }
                        });
                        ui.end_row();

                        ui.label("");
                        ui.vertical(|ui| {
                            if d.opts.formats != Formats::All {
                                changed |= ui
                                    .checkbox(&mut d.opts.substitute, tr!("Fehlt das Format: ein anderes nehmen"))
                                    .on_hover_text(tr!("Hat eine Aufnahme z. B. nur RAF, aber „nur JPG“ ist gewählt, wird stattdessen das RAF (bzw. HIF) kopiert. Sonst bleibt die Aufnahme weg."))
                                    .changed();
                            }
                            changed |= ui.checkbox(&mut d.opts.videos, tr!("Videos mitnehmen")).changed();
                            changed |= ui
                                .checkbox(&mut d.opts.xmp, tr!("XMP-Sidecars (Bewertung, Stichwörter, Personen)"))
                                .on_hover_text(tr!("Die .xmp-Dateien neben den Fotos – damit sehen Lightroom, digiKam usw. Sterne und Stichwörter auch in der Kopie"))
                                .changed();
                            changed |= ui
                                .checkbox(&mut d.opts.sidecars, tr!("Weitere Sidecars (DxO .dop, RawTherapee .pp3, Greycard .gcd)"))
                                .on_hover_text(tr!("Bearbeitungsstände anderer Programme mitkopieren"))
                                .changed();
                        });
                        ui.end_row();

                        ui.label(tr!("Schon im Ziel"));
                        ui.horizontal_wrapped(|ui| {
                            changed |= ui
                                .radio_value(&mut d.opts.existing, Existing::Skip, tr!("gleiche überspringen"))
                                .on_hover_text(tr!("Liegt eine gleich große Datei mit gleichem Datum schon im Ziel (früherer Export), wird sie nicht noch einmal kopiert. Andere Dateien gleichen Namens werden nie überschrieben: die Aufnahme bekommt ein Suffix (_2)."))
                                .changed();
                            changed |= ui
                                .radio_value(&mut d.opts.existing, Existing::Rename, tr!("immer daneben legen (_2)"))
                                .on_hover_text(tr!("Jede Aufnahme, deren Name im Ziel schon vorkommt, wird mit Suffix _2, _3 … daneben kopiert"))
                                .changed();
                        });
                        ui.end_row();
                    });
                    if pick {
                        let mut dlg = rfd::FileDialog::new().set_title(tr!("Album „{name}“ exportieren nach", name = d.name));
                        if Path::new(d.target.trim()).is_dir() {
                            dlg = dlg.set_directory(d.target.trim());
                        }
                        if let Some(f) = dlg.pick_folder() {
                            d.target = f.display().to_string();
                            changed = true;
                        }
                    }
                    ui.add_space(space::M);
                    ui.separator();
                    ui.add_space(space::S);
                    let ready = summary(ui, d);
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(ready, egui::Button::new(RichText::new(tr!("Exportieren")).strong())).clicked() {
                            start = true;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                }
                Stage::Running { progress, cancel, .. } => {
                    let p = progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let f = if p.bytes_total > 0 { p.bytes_done as f32 / p.bytes_total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(f).text(tr!("{done} von {total}", done = size_text(p.bytes_done), total = size_text(p.bytes_total))));
                    ui.add_space(space::XS);
                    ui.label(RichText::new(tr!("Datei {n} von {total}: {name}", n = (p.files_done + 1).min(p.files_total), total = p.files_total, name = p.current)).color(st::MUTED));
                    ui.add_space(space::M);
                    if ui
                        .add_enabled(!cancel.load(Ordering::Relaxed), egui::Button::new(tr!("Abbrechen")))
                        .on_hover_text(tr!("Schon kopierte Dateien bleiben im Zielordner, die gerade begonnene Kopie wird entfernt"))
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
                    ui.label(trn!(r.copied, "{n} Datei kopiert und geprüft ({size}).", "{n} Dateien kopiert und geprüft ({size}).", size = size_text(r.bytes)));
                    if r.skipped > 0 {
                        ui.label(trn!(r.skipped, "{n} Datei lag schon im Ziel und wurde übersprungen.", "{n} Dateien lagen schon im Ziel und wurden übersprungen."));
                    }
                    if !r.errors.is_empty() {
                        ui.add_space(space::S);
                        ui.label(RichText::new(tr!("{n} Fehler – nicht kopiert:", n = r.errors.len())).color(st::REJECT));
                        let lines: Vec<(Status, String)> = r.errors.iter().map(|e| (Status::Error, e.clone())).collect();
                        fotocore::ui_kit::log_lines(ui, "export-errors", &lines, 180.0);
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.button(tr!("Zielordner öffnen")).clicked() {
                            let _ = fotocore::os::open(Path::new(d.target.trim()));
                        }
                        if ui.button(RichText::new(tr!("Schließen")).strong()).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                }
            }
        });
        if changed {
            d.replan(ctx);
        }
        if start {
            self.start_export(ctx);
        }
        if close {
            self.export = None;
        }
    }

    /// Startet das Kopieren im Hintergrund und merkt sich Ziel und Optionen.
    fn start_export(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.export else { return };
        let Some(Ok(plan)) = d.plan.clone() else { return };
        self.settings.export_dir = d.target.trim().to_string();
        self.settings.export = d.opts;
        self.settings.save();
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        {
            let (progress, cancel, ctx) = (progress.clone(), cancel.clone(), ctx.clone());
            std::thread::spawn(move || {
                let mut last = Instant::now();
                let report = export::run(&plan, &cancel, &mut |p| {
                    *progress.lock().unwrap_or_else(|e| e.into_inner()) = p.clone();
                    if last.elapsed() > Duration::from_millis(100) {
                        last = Instant::now();
                        ctx.request_repaint();
                    }
                });
                let _ = tx.send(report);
                ctx.request_repaint();
            });
        }
        log::info!("Album „{}“ exportieren nach {}", d.name, d.target.trim());
        d.stage = Stage::Running { progress, cancel, rx };
    }

    /// Test: `FOTORATING_EXPORT_SHOT=<ordner>` öffnet den Export-Dialog für das Album
    /// `FOTORATING_EXPORT_ALBUM` (ID, sonst das erste) mit Ziel `FOTORATING_EXPORT_TARGET`
    /// (sonst `<ordner>\ziel`), speichert `1-export.png` (Zusammenfassung), `2-nur-jpg.png`
    /// (Format „nur JPG“ ohne Ersatz) und beendet sich. Mit `FOTORATING_EXPORT_RUN=1` wird
    /// danach exportiert und `3-fertig.png` aufgenommen – nur mit Testdaten verwenden!
    fn run_export_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::AtomicU32;
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<Instant>> = Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_EXPORT_SHOT").map(PathBuf::from) else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let target = std::env::var_os("FOTORATING_EXPORT_TARGET").map(PathBuf::from).unwrap_or_else(|| dir.join("ziel"));
        let run = std::env::var_os("FOTORATING_EXPORT_RUN").is_some();
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        let step = STEP.load(Ordering::SeqCst);
        let planned = self.export.as_ref().is_some_and(|d| !d.planning() && d.plan.is_some());
        let done = self.export.as_ref().is_some_and(|d| matches!(d.stage, Stage::Done(_)));
        let mut next = || {
            *at = Some(Instant::now());
            STEP.store(step + 1, Ordering::SeqCst);
        };
        match step {
            0 if t > 2.5 => {
                let id = std::env::var("FOTORATING_EXPORT_ALBUM").ok().and_then(|v| v.parse().ok()).or_else(|| self.albums.first().map(|a| a.id));
                match id {
                    Some(id) => self.open_export(ctx, id),
                    None => {
                        log::warn!("Export-Hook: kein Album vorhanden");
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                if let Some(d) = &mut self.export {
                    d.target = target.display().to_string();
                    d.opts = Options::default();
                    d.replan(ctx);
                }
                next();
            }
            1 if planned && t > 1.0 => {
                super::settings_win::shot(ctx, dir.join("1-export.png"));
                next();
            }
            2 if t > 1.0 => {
                if let Some(d) = &mut self.export {
                    d.opts.formats = Formats::Jpg;
                    d.opts.substitute = false;
                    d.replan(ctx);
                }
                next();
            }
            3 if planned && t > 1.0 => {
                super::settings_win::shot(ctx, dir.join("2-nur-jpg.png"));
                next();
            }
            4 if t > 1.0 => {
                if run && let Some(d) = &mut self.export {
                    d.opts = Options::default();
                    d.replan(ctx);
                }
                next();
            }
            5 if (!run || planned) && t > 1.0 => {
                if run {
                    self.start_export(ctx);
                }
                next();
            }
            6 if (!run || done) && t > 1.0 => {
                if run {
                    super::settings_win::shot(ctx, dir.join("3-fertig.png"));
                }
                next();
            }
            7 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

/// Zusammenfassung des Plans; gibt zurück, ob der Export starten kann.
fn summary(ui: &mut egui::Ui, d: &ExportDialog) -> bool {
    if d.target.trim().is_empty() {
        ui.label(RichText::new(tr!("Bitte einen Zielordner wählen.")).color(st::MUTED));
        return false;
    }
    let plan = match (&d.plan, d.planning()) {
        (_, true) | (None, _) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr!("Dateien werden gezählt …"));
            });
            return false;
        }
        (Some(Err(e)), _) => {
            ui.label(RichText::new(e).color(st::REJECT));
            return false;
        }
        (Some(Ok(p)), _) => p,
    };
    let mut parts = vec![trn!(plan.files(Role::Photo), "{n} Foto-Datei", "{n} Foto-Dateien")];
    for role in [Role::Video, Role::Xmp, Role::Sidecar] {
        let n = plan.files(role);
        if n > 0 {
            parts.push(match role {
                Role::Video => trn!(n, "{n} Video", "{n} Videos"),
                Role::Xmp => tr!("{n} XMP", n),
                _ => trn!(n, "{n} weiterer Sidecar", "{n} weitere Sidecars"),
            });
        }
    }
    ui.label(
        RichText::new(tr!(
            "{files} aus {shots} – {size}",
            files = trn!(plan.items.len(), "{n} Datei", "{n} Dateien"),
            shots = trn!(plan.exported_shots, "{n} Aufnahme", "{n} Aufnahmen"),
            size = size_text(plan.bytes)
        ))
        .strong(),
    );
    ui.label(RichText::new(parts.join(" · ")).color(st::MUTED));
    match plan.free {
        Some(free) => {
            let col = if plan.space_ok() { st::MUTED } else { st::REJECT };
            ui.label(RichText::new(tr!("Frei am Ziel: {size}", size = size_text(free))).color(col));
        }
        None => {
            ui.label(RichText::new(tr!("Freien Platz am Ziel nicht ermittelbar")).color(st::WARNING));
        }
    }
    let mut notes: Vec<(Status, String)> = Vec::new();
    if !plan.space_ok() {
        notes.push((Status::Error, tr!("Nicht genug Platz im Zielordner.").into()));
    }
    if plan.already > 0 {
        notes.push((Status::Info, trn!(plan.already, "{n} Datei liegt schon im Ziel und wird übersprungen.", "{n} Dateien liegen schon im Ziel und werden übersprungen.")));
    }
    if plan.renamed > 0 {
        notes.push((
            Status::Info,
            trn!(
                plan.renamed,
                "{n} Aufnahme bekommt ein Suffix (_2 …), weil der Name im Ziel oder im Album schon vorkommt – samt Sidecars.",
                "{n} Aufnahmen bekommen ein Suffix (_2 …), weil der Name im Ziel oder im Album schon vorkommt – samt Sidecars."
            ),
        ));
    }
    let missing = plan.missing_format.len();
    if missing > 0 {
        let what = d.opts.formats.label();
        let text = if plan.substituted > 0 {
            trn!(missing, "{n} Aufnahme ohne „{what}“: {sub} davon mit anderem Format.", "{n} Aufnahmen ohne „{what}“: {sub} davon mit anderem Format.", what, sub = plan.substituted)
        } else {
            trn!(missing, "{n} Aufnahme ohne „{what}“ wird übersprungen (siehe Liste).", "{n} Aufnahmen ohne „{what}“ werden übersprungen (siehe Liste).", what)
        };
        notes.push((Status::Warn, text));
    }
    if !plan.unreachable.is_empty() {
        notes.push((Status::Warn, trn!(plan.unreachable.len(), "{n} Datei nicht erreichbar (Laufwerk fehlt oder Datei gelöscht).", "{n} Dateien nicht erreichbar (Laufwerk fehlt oder Datei gelöscht).")));
    }
    if plan.items.is_empty() && plan.already == 0 {
        notes.push((Status::Error, tr!("Nichts zu exportieren.").into()));
    }
    if !notes.is_empty() {
        ui.add_space(space::S);
        fotocore::ui_kit::log_lines(ui, "export-notes", &notes, 120.0);
    }
    if missing > 0 || !plan.unreachable.is_empty() {
        egui::CollapsingHeader::new(tr!("Betroffene Aufnahmen")).id_salt("export-missing").show(ui, |ui| {
            let mut lines: Vec<(Status, String)> = plan.missing_format.iter().map(|m| (Status::Warn, tr!("Format fehlt: {m}", m))).collect();
            lines.extend(plan.unreachable.iter().map(|p| (Status::Error, tr!("nicht erreichbar: {path}", path = p.display()))));
            lines.truncate(500);
            fotocore::ui_kit::log_lines(ui, "export-missing-list", &lines, 160.0);
        });
    }
    !plan.items.is_empty() && plan.space_ok()
}
