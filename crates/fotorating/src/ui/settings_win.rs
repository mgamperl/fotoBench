//! Einstellungsfenster (⚙) mit den Tabs „Allgemein“, „Pfade und Speicherorte“ und „Backups“.
//!
//! * Allgemein: alle Programmeinstellungen, die früher im ⚙-Menü standen.
//! * Pfade und Speicherorte: Datenbank, Vorschau-Cache, Modelle, Protokolle verlegen
//!   (`fotocore::paths`, Umzug über `fotocore::relocate`). Zielordner werden in einem Thread
//!   geprüft; Cache/Modelle/Protokolle ziehen im Hintergrund mit Fortschritt und Abbrechen um.
//!   Die Datenbank zieht beim Neustart von fotoLib um, wenn kein anderes Programm sie offen hat
//!   (fotoSync wird dafür beendet und danach wieder gestartet).
//!   Je Speicherort steht die Belegung („1,8 GB in 52.310 Dateien · 120 GB frei“), gezählt
//!   in einem Thread beim Öffnen des Tabs und nach Umzug/Löschen (`relocate::usage`).
//!   Darunter der Abschnitt „KI-Modelle“ ([`models`]): Zustand prüfen, neu herunterladen,
//!   alte Dateien entfernen.
//! * Backups: der Inhalt von `backup.rs`, eingebettet.
//!
//! Screenshot-Hook: `FOTORATING_SETTINGS_SHOTS=<ordner>` (siehe [`App::run_settings_shots`]).

mod models;
mod programs;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, RichText, Vec2};
use fotocore::paths::{self, Kind};
use fotocore::relocate::{self, TargetCheck};
use fotocore::theme::{font, space};
use fotocore::tr;

use super::App;
use crate::style as st;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tab {
    #[default]
    General,
    Paths,
    Programs,
    Backups,
}

#[derive(Default)]
pub(super) struct SettingsWin {
    pub open: bool,
    pub tab: Tab,
    change: Option<Change>,
    /// Laufende Programme (für den Datenbank-Umzug), zuletzt geprüft.
    others: Vec<&'static str>,
    others_at: Option<Instant>,
    /// Ergebnis eines Datenbank-Umzugs beim Start (einmal anzeigen).
    startup: Option<Result<String, String>>,
    /// Belegung ist für die aktuelle Anzeige des Tabs gezählt (sonst neu zählen).
    usage_shown: bool,
    /// Belegung je Speicherort (Index wie `Kind::ALL`); `None` = wird berechnet.
    usage: [Option<relocate::Usage>; 4],
    usage_rx: Option<mpsc::Receiver<(usize, relocate::Usage)>>,
    usage_cancel: Arc<AtomicBool>,
    models: models::ModelsUi,
    pub programs: programs::ProgramsUi,
}

impl SettingsWin {
    pub fn new() -> SettingsWin {
        SettingsWin { startup: crate::STARTUP_MOVE.get().cloned(), ..Default::default() }
    }
}

/// Ein Speicherort wird geändert.
struct Change {
    kind: Kind,
    from: PathBuf,
    to: PathBuf,
    check: Option<TargetCheck>,
    check_rx: Option<mpsc::Receiver<TargetCheck>>,
    /// Vorhandene Dateien mitnehmen (Cache: aus = neu erzeugen, alten löschen).
    take_files: bool,
    /// Datenbank: die am Ziel vorhandene übernehmen.
    use_existing: bool,
    stage: Stage,
}

enum Stage {
    Ask,
    Running { progress: Arc<Mutex<(u64, u64)>>, cancel: Arc<AtomicBool>, rx: mpsc::Receiver<Done> },
    /// Datenbank: fotoSync wurde gebeten, sich zu beenden.
    WaitFotosync { since: Instant },
    Done(Done),
}

struct Done {
    ok: bool,
    text: String,
    details: Vec<String>,
}

fn kind_help(kind: Kind) -> &'static str {
    match kind {
        Kind::Library => {
            tr!("Index aller Fotos mit Alben, Personen, Gesichtern und Messwerten. Bewertungen und Stichwörter stehen zusätzlich in den XMP-Dateien. Umziehen geht nur, wenn fotoSync, fotoViewer und weitere fotoLib-Fenster beendet sind; fotoLib startet dafür neu.")
        }
        Kind::Previews => tr!("Miniaturen, Vorschauen und Gesichtsausschnitte. Lässt sich jederzeit neu erzeugen; ein schnelles Laufwerk (SSD) macht die Galerie flott."),
        Kind::Models => tr!("KI-Modelle für Gesichtserkennung und KI-Bewertung (zusammen etwa 410 MB), werden beim ersten Gebrauch geladen."),
        Kind::Logs => tr!("Protokolle aller Programme sowie Listen von Umbenennen und Umsortieren. Laufende Programme schreiben bis zu ihrem nächsten Start in den alten Ordner."),
    }
}

fn bytes(b: u64) -> String {
    fotocore::backup_state::format_bytes(b)
}

impl App {
    /// Öffnet das Einstellungsfenster auf einem Tab.
    pub(super) fn open_settings(&mut self, tab: Tab) {
        self.settings_win.open = true;
        self.settings_win.tab = tab;
    }

    pub(super) fn ui_settings(&mut self, ctx: &egui::Context) {
        self.run_settings_shots(ctx);
        // Die Backup-Einstellungen leben jetzt als Tab hier (Kontextmenü „Backup“ öffnet sie)
        if self.backup.open {
            self.backup.open = false;
            self.open_settings(Tab::Backups);
        }
        if let Some(r) = self.settings_win.startup.take() {
            self.open_settings(Tab::Paths);
            self.settings_win.change = Some(Change {
                kind: Kind::Library,
                from: PathBuf::new(),
                to: paths::library_dir(),
                check: None,
                check_rx: None,
                take_files: true,
                use_existing: false,
                stage: Stage::Done(match r {
                    Ok(t) => Done { ok: true, text: t, details: Vec::new() },
                    Err(e) => Done { ok: false, text: tr!("Der Umzug der Datenbank hat nicht geklappt – sie liegt unverändert am alten Ort. {e}", e), details: Vec::new() },
                }),
            });
        }
        if !self.settings_win.open || self.settings_win.tab != Tab::Paths {
            // Beim nächsten Öffnen des Tabs neu zählen
            self.settings_win.usage_shown = false;
        }
        if !self.settings_win.open {
            return;
        }
        let mut close = false;
        fotocore::ui_kit::dialog_sized(ctx, "settings-window", Vec2::new(780.0, 820.0), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Einstellungen")).font(st::semibold(font::TITLE)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Schließen")).clicked() || (self.settings_win.change.is_none() && ui.input(|i| i.key_pressed(Key::Escape))) {
                        close = true;
                    }
                });
            });
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                for (t, label, tip) in [
                    (Tab::General, tr!("Allgemein"), tr!("Bewertungen, Bedienung, Hintergrundarbeit")),
                    (Tab::Paths, tr!("Pfade und Speicherorte"), tr!("Wo Datenbank, Vorschau-Cache, Modelle und Protokolle liegen")),
                    (Tab::Programs, tr!("Programme"), tr!("Programme für Rechtsklick → „Öffnen in“ (DxO PhotoLab, greycard, LightCraft …)")),
                    (Tab::Backups, tr!("Backups"), tr!("Backup-Jobs von fotoSync")),
                ] {
                    if ui.selectable_label(self.settings_win.tab == t, RichText::new(label).font(st::semibold(font::BODY))).on_hover_text(tip).clicked() {
                        self.settings_win.tab = t;
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.settings_win.tab {
                Tab::General => self.ui_settings_general(ui),
                Tab::Paths => self.ui_settings_paths(ui),
                Tab::Programs => self.ui_settings_programs(ui),
                Tab::Backups => self.ui_backup_embedded(ui),
            });
        });
        if close {
            self.settings_win.open = false;
            // beim nächsten Öffnen neu suchen (Programm inzwischen installiert?)
            self.settings_win.programs.reset();
        }
        if self.settings_win.tab == Tab::Backups {
            self.ui_backup_dialogs(ctx);
        }
        if self.settings_win.tab == Tab::Paths {
            self.ui_models_confirm(ctx);
        }
        self.ui_look_keywords_ask(ctx);
        self.ui_path_change(ctx);
    }

    /// Belegung aller Speicherorte im Hintergrund neu zählen (bricht eine laufende Zählung ab).
    fn refresh_usage(&mut self, ctx: &egui::Context) {
        let sw = &mut self.settings_win;
        sw.usage_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        sw.usage_cancel = cancel.clone();
        sw.usage = [None; 4];
        sw.usage_shown = true;
        let (tx, rx) = mpsc::channel();
        sw.usage_rx = Some(rx);
        let dirs: Vec<(Kind, PathBuf)> = Kind::ALL.iter().map(|&k| (k, paths::dir(k))).collect();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            fotocore::os::background_thread();
            // Kleine Ordner zuerst, damit die Anzeige schnell steht; der Cache zuletzt
            let mut order: Vec<usize> = (0..dirs.len()).collect();
            order.sort_by_key(|&i| dirs[i].0 == Kind::Previews);
            for i in order {
                let u = relocate::usage(dirs[i].0, &dirs[i].1, &|| cancel.load(Ordering::Relaxed));
                if cancel.load(Ordering::Relaxed) || tx.send((i, u)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
    }

    /// Ergebnisse der Zählung übernehmen.
    fn poll_usage(&mut self, ctx: &egui::Context) {
        let sw = &mut self.settings_win;
        let Some(rx) = &sw.usage_rx else { return };
        loop {
            match rx.try_recv() {
                Ok((i, u)) => sw.usage[i] = Some(u),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(250));
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    sw.usage_rx = None;
                    break;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tab „Allgemein“
    // -----------------------------------------------------------------------

    fn ui_settings_general(&mut self, ui: &mut egui::Ui) {
        let section = |ui: &mut egui::Ui, t: &str| {
            ui.add_space(space::M);
            ui.label(RichText::new(t).font(st::semibold(font::BODY)).color(st::ACCENT));
            ui.add_space(space::XS);
        };
        section(ui, tr!("Sprache"));
        fotocore::ui_kit::language_choice(ui);

        section(ui, tr!("Bewertungen und Sidecars"));
        if ui
            .checkbox(&mut self.settings.embed_jpeg, tr!("Bewertung zusätzlich in JPGs einbetten"))
            .on_hover_text(tr!("Für Lightroom (JPG als eigenes Foto), DxO und LightCraft. Verändert die Kamera-JPGs (nur den XMP-Block)."))
            .changed()
        {
            self.settings.save();
        }
        if ui
            .checkbox(&mut self.settings.greycard_xmp, tr!("Sidecar auch als <Bild>.RAF.xmp (Greycard)"))
            .on_hover_text(tr!("Liegt neben einem RAW ein JPG/HIF, liest Greycard <Bild>.xmp nicht. fotoLib legt dann zusätzlich <Bild>.RAF.xmp mit demselben Inhalt an (liest auch darktable)."))
            .changed()
        {
            self.settings.save();
        }
        if ui
            .checkbox(&mut self.settings.event_keywords, tr!("Ereignis des Ordners als Stichwort"))
            .on_hover_text(tr!("Fotos in einem Ordner wie „20130828_Hamburg“ bekommen „Hamburg“ als Stichwort (in der XMP-Sidecar) – nach Import, Umsortieren, Ereignis ändern und für den Bestand im Hintergrund. Es wird nur ergänzt, nie entfernt."))
            .changed()
        {
            self.settings.save();
        }
        self.look_keywords_setting(ui);

        section(ui, tr!("Bedienung"));
        if ui
            .checkbox(&mut self.settings.advance_on_stars, tr!("Auto-Weiter auch nach Sternen"))
            .on_hover_text(tr!("Aus: Auto-Weiter springt nur nach Pick, Reject und „zu löschen“ weiter – Sterne kannst du in Ruhe ändern."))
            .changed()
        {
            self.settings.save();
        }
        ui.horizontal(|ui| {
            ui.label(tr!("Zoom mit Leertaste"));
            for (z, l) in [(1.0, "100 %"), (2.0, "200 %")] {
                if ui.selectable_label(self.settings.zoom == z, l).clicked() {
                    self.settings.zoom = z;
                    self.settings.save();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Miniaturen"));
            if ui.add(egui::Slider::new(&mut self.settings.thumb_size, 100.0..=420.0).suffix(" px")).changed() {
                self.settings.save();
            }
        });
        if ui.checkbox(&mut self.settings.show_sources, tr!("Seitenleiste mit Quellen anzeigen")).on_hover_text(tr!("Ordner, Importe, Alben links")).changed() {
            self.settings.save();
        }
        section(ui, tr!("Hintergrundarbeit"));
        if ui
            .checkbox(&mut self.settings.ai_quality, tr!("KI-Bewertung (Qualität, Schärfe)"))
            .on_hover_text(
                tr!("Bewertet alle Fotos im Hintergrund mit einem KI-Modell (SigLIP): Gesamteindruck und Schärfe, filterbar und Teil des Qualitätswerts, dazu die Suche nach dem Bildinhalt im Suchfeld. Lädt einmalig 372 MB (für die Suche beim ersten Suchtext weitere 223 MB), rechnet mit niedriger Priorität (Grafikkarte, falls möglich) und pausiert während eines Backups. Aus = keine Rechenlast."),
            )
            .changed()
        {
            self.settings.save();
            self.ai.enabled.store(self.settings.ai_quality, Ordering::Relaxed);
            fotocore::semantic::set_enabled(self.settings.ai_quality);
        }

        section(ui, tr!("Hilfe"));
        ui.horizontal(|ui| {
            if ui.button(tr!("Handbuch")).on_hover_text(tr!("Ausführliche Anleitung zu fotoLib, fotoViewer und fotoSync")).clicked() {
                self.open_manual();
                self.settings_win.open = false;
            }
            if ui.button(tr!("Tastenkürzel")).on_hover_text(tr!("Übersicht der Tasten (auch mit ? oder F1)")).clicked() {
                self.help.open_tab(fotocore::help_window::Tab::Shortcuts);
                self.settings_win.open = false;
            }
            if ui.button(tr!("Versionen und Updates")).on_hover_text(tr!("Installierte Version, Versionshinweise und Updates")).clicked() {
                self.help.open_tab(fotocore::help_window::Tab::Versions);
                self.settings_win.open = false;
            }
        });
    }

    // -----------------------------------------------------------------------
    // Tab „Pfade und Speicherorte“
    // -----------------------------------------------------------------------

    fn ui_settings_paths(&mut self, ui: &mut egui::Ui) {
        if !self.settings_win.usage_shown {
            self.refresh_usage(ui.ctx());
            self.settings_win.models.refresh();
        }
        self.poll_usage(ui.ctx());
        let models_busy = self.settings_win.models.busy();
        ui.add_space(space::S);
        ui.label(
            RichText::new(tr!("Hier legst du fest, wo fotoSync, fotoLib und fotoViewer ihre Daten ablegen. Alle Programme verwenden dieselben Ordner. Beim Ändern bietet fotoLib an, die vorhandenen Dateien mitzunehmen – geprüft, ohne etwas zu überschreiben."))
                .color(st::MUTED),
        );
        let cfg = paths::config();
        if let Some(p) = &cfg.pending_library_move {
            ui.add_space(space::S);
            ui.label(RichText::new(tr!("Vorgemerkt: Die Datenbank zieht beim nächsten Start von fotoLib nach {path} um.", path = p.to.display())).color(st::WARNING));
        }
        let env_models = std::env::var_os("FOTOFACES_MODELS").is_some();
        let mut start: Option<(Kind, PathBuf)> = None;
        for (ki, kind) in Kind::ALL.into_iter().enumerate() {
            let usage = self.settings_win.usage[ki];
            ui.add_space(space::M);
            egui::Frame::group(ui.style()).inner_margin(egui::Margin::same(space::M as i8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let dir = paths::dir(kind);
                let custom = cfg.get(kind).is_some_and(|p| p.is_absolute());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(kind.label()).font(st::semibold(font::BODY)));
                    ui.label(RichText::new(if custom { tr!("eigener Ordner") } else { tr!("Standard") }).color(if custom { st::ACCENT } else { st::MUTED }));
                });
                ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace()).truncate()).on_hover_text(dir.display().to_string());
                ui.horizontal(|ui| match usage {
                    Some(u) => {
                        ui.label(RichText::new(tr!("Belegt: {usage}", usage = u.text())))
                            .on_hover_text(tr!("Gezählt werden nur die Dateien dieses Speicherorts; andere Dateien im selben Ordner nicht. Frei: Platz auf dem Laufwerk."));
                    }
                    None => {
                        ui.spinner();
                        ui.label(RichText::new(tr!("Belegung wird berechnet …")).color(st::MUTED));
                    }
                });
                if kind == Kind::Models && env_models {
                    ui.label(RichText::new(tr!("Festgelegt über die Umgebungsvariable FOTOFACES_MODELS – hier nicht änderbar.")).color(st::WARNING));
                }
                ui.label(RichText::new(kind_help(kind)).color(st::MUTED).size(font::SMALL));
                ui.horizontal(|ui| {
                    let editable = !(kind == Kind::Models && (env_models || models_busy)) && cfg.pending_library_move.is_none();
                    if ui.add_enabled(editable, egui::Button::new(tr!("Ändern …"))).on_hover_text(tr!("Neuen Ordner wählen; danach fragt fotoLib, ob die Dateien mitkommen")).clicked()
                        && let Some(to) = rfd::FileDialog::new().set_title(tr!("{kind} – neuer Ordner", kind = kind.label())).set_directory(&dir).pick_folder()
                    {
                        start = Some((kind, to));
                    }
                    if ui.button(tr!("Im {fm} zeigen", fm = fotocore::os::FILE_MANAGER)).clicked() {
                        let _ = std::fs::create_dir_all(&dir);
                        if let Err(e) = fotocore::os::open(&dir) {
                            log::warn!("Ordner öffnen: {e:#}");
                        }
                    }
                    if custom
                        && ui
                            .add_enabled(editable, egui::Button::new(tr!("Auf Standard zurücksetzen")))
                            .on_hover_text(paths::default_dir(kind).display().to_string())
                            .clicked()
                    {
                        start = Some((kind, paths::default_dir(kind)));
                    }
                });
            });
        }
        ui.add_space(space::S);
        if ui
            .add_enabled(self.settings_win.usage_rx.is_none(), egui::Button::new(tr!("Belegung neu zählen")))
            .on_hover_text(tr!("Belegung und freien Platz aller Speicherorte neu ermitteln (wird beim Öffnen des Tabs und nach einem Umzug von selbst gezählt)"))
            .clicked()
        {
            self.settings_win.usage_shown = false;
        }
        self.ui_settings_models(ui);
        ui.add_space(space::M);
        ui.label(
            RichText::new(tr!(
                "Fest bleiben Einstellungen, Sperr- und Statusdateien in {path} – daran finden sich die Programme gegenseitig.",
                path = paths::app_dir().display()
            ))
            .color(st::MUTED)
            .size(font::SMALL),
        );
        if let Some((kind, to)) = start {
            self.start_path_change(kind, to);
        }
    }

    /// Beginnt eine Änderung: Ziel im Hintergrund prüfen, dann nachfragen.
    pub(super) fn start_path_change(&mut self, kind: Kind, to: PathBuf) {
        let from = paths::dir(kind);
        let (tx, rx) = mpsc::channel();
        {
            let (from, to) = (from.clone(), to.clone());
            std::thread::spawn(move || {
                let _ = tx.send(relocate::check_target(kind, &from, &to));
            });
        }
        self.settings_win.others_at = None;
        self.settings_win.change = Some(Change { kind, from, to, check: None, check_rx: Some(rx), take_files: true, use_existing: false, stage: Stage::Ask });
    }

    /// Rückfrage, Fortschritt und Ergebnis einer Änderung.
    fn ui_path_change(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.settings_win.change else { return };
        if let Some(rx) = &c.check_rx {
            if let Ok(chk) = rx.try_recv() {
                c.use_existing = chk.existing_library;
                c.check = Some(chk);
                c.check_rx = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        // Laufende Programme (nur für die Datenbank) alle zwei Sekunden neu ermitteln
        if c.kind == Kind::Library && matches!(c.stage, Stage::Ask | Stage::WaitFotosync { .. }) {
            if self.settings_win.others_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                self.settings_win.others = relocate::running_programs();
                self.settings_win.others_at = Some(Instant::now());
            }
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let others = self.settings_win.others.clone();
        let mut finish = false;
        let mut confirm = false;
        let mut restart = false;
        // Fortschritt / Ende eines Hintergrund-Umzugs
        if let Stage::Running { rx, .. } = &c.stage {
            match rx.try_recv() {
                Ok(d) => c.stage = Stage::Done(d),
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(mpsc::TryRecvError::Disconnected) => c.stage = Stage::Done(Done { ok: false, text: tr!("Umzug abgebrochen").into(), details: Vec::new() }),
            }
        }
        if let Stage::WaitFotosync { since } = c.stage {
            if !others.contains(&"fotoSync") {
                restart = true;
            } else if since.elapsed() > Duration::from_secs(180) {
                relocate::clear_fotosync_quit_request();
                c.stage = Stage::Done(Done {
                    ok: false,
                    text: tr!("fotoSync hat sich nicht beendet (läuft ein Sync oder Backup?). Bitte später erneut versuchen oder fotoSync über das Tray-Symbol beenden.").into(),
                    details: Vec::new(),
                });
            }
        }
        fotocore::ui_kit::dialog(ctx, "path-change", 620.0, false, |ui| {
            ui.label(RichText::new(tr!("{kind} verlegen", kind = c.kind.label())).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            if !matches!(&c.stage, Stage::Done(_)) || !c.from.as_os_str().is_empty() {
                egui::Grid::new(ui.scope_id().with("von-nach")).num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
                    ui.label(RichText::new(tr!("Bisher")).color(st::MUTED));
                    ui.add(egui::Label::new(RichText::new(c.from.display().to_string()).monospace()).truncate());
                    ui.end_row();
                    ui.label(RichText::new(tr!("Neu")).color(st::MUTED));
                    ui.add(egui::Label::new(RichText::new(c.to.display().to_string()).monospace()).truncate());
                    ui.end_row();
                });
                ui.add_space(space::S);
            }
            match &mut c.stage {
                Stage::Ask => {
                    let Some(chk) = &c.check else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr!("Prüfe den Ordner …"));
                        });
                        if ui.button(tr!("Abbrechen")).clicked() {
                            finish = true;
                        }
                        return;
                    };
                    let free = chk.free.map(bytes).unwrap_or_else(|| "?".into());
                    ui.label(tr!("Vorhandene Dateien: {size} · frei am Ziel: {free}", size = bytes(chk.needed), free));
                    for e in &chk.errors {
                        ui.label(RichText::new(format!("✖ {e}")).color(st::REJECT));
                    }
                    for w in &chk.warnings {
                        ui.label(RichText::new(format!("⚠ {w}")).color(st::WARNING));
                    }
                    ui.add_space(space::S);
                    let mut blocked = !chk.ok();
                    match c.kind {
                        Kind::Previews => {
                            ui.radio_value(&mut c.take_files, true, tr!("Vorhandene Vorschauen mitnehmen (verschieben)"));
                            ui.radio_value(&mut c.take_files, false, tr!("Neu erzeugen – alten Cache löschen (geht schneller, Galerie lädt erst langsamer)"));
                        }
                        Kind::Models | Kind::Logs => {
                            ui.checkbox(&mut c.take_files, tr!("Vorhandene Dateien mitnehmen (verschieben)"));
                        }
                        Kind::Library => {
                            if chk.existing_library {
                                ui.radio_value(&mut c.use_existing, true, tr!("Die Datenbank am Ziel übernehmen (die bisherige bleibt liegen)"));
                                ui.radio_value(&mut c.use_existing, false, tr!("Bisherige Datenbank mitnehmen"))
                                    .on_hover_text(tr!("Geht nur, wenn am Ziel keine library.sqlite liegt – sie wird nie überschrieben"));
                                if !c.use_existing {
                                    blocked = true;
                                }
                            } else {
                                ui.label(tr!("Die Datenbank wird kopiert, geprüft (Prüfsumme und SQLite-Prüfung) und erst dann am alten Ort in den Papierkorb gelegt."));
                            }
                            let blockers: Vec<&str> = others.iter().copied().filter(|p| *p != "fotoSync").collect();
                            if !blockers.is_empty() {
                                blocked = true;
                                ui.label(RichText::new(tr!("Bitte zuerst beenden: {programs} (sie haben die Datenbank offen).", programs = blockers.join(", "))).color(st::WARNING));
                            }
                            if others.contains(&"fotoSync") {
                                ui.label(RichText::new(tr!("fotoSync läuft: Es wird für den Umzug beendet (sobald kein Sync oder Backup läuft) und danach wieder gestartet.")).color(st::MUTED));
                            }
                            ui.label(RichText::new(tr!("fotoLib startet dafür neu.")).color(st::MUTED));
                        }
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        let label = match c.kind {
                            Kind::Library => tr!("Umziehen und fotoLib neu starten"),
                            _ if c.take_files => tr!("Umziehen"),
                            _ => tr!("Umstellen"),
                        };
                        if ui.add_enabled(!blocked, egui::Button::new(RichText::new(label).strong())).clicked() {
                            confirm = true;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            finish = true;
                        }
                    });
                }
                Stage::Running { progress, cancel, .. } => {
                    let (done, total) = *progress.lock().unwrap_or_else(|e| e.into_inner());
                    let f = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(f).text(tr!("{done} von {total}", done = bytes(done), total = bytes(total))));
                    ui.add_space(space::S);
                    if ui.add_enabled(!cancel.load(Ordering::Relaxed), egui::Button::new(tr!("Abbrechen"))).on_hover_text(tr!("Schon verschobene Dateien bleiben am neuen Ort; der Rest bleibt am alten – nichts geht verloren")).clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                Stage::WaitFotosync { .. } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr!("Warte, bis sich fotoSync beendet (nach einem laufenden Sync oder Backup) …"));
                    });
                    if ui.button(tr!("Abbrechen")).clicked() {
                        relocate::clear_fotosync_quit_request();
                        finish = true;
                    }
                }
                Stage::Done(d) => {
                    ui.label(RichText::new(&d.text).color(if d.ok { st::TEXT } else { st::REJECT }));
                    if !d.details.is_empty() {
                        ui.add_space(space::S);
                        let lines: Vec<(fotocore::ui_kit::Status, String)> = d.details.iter().map(|t| (fotocore::ui_kit::Status::Warn, t.clone())).collect();
                        fotocore::ui_kit::log_lines(ui, "path-change-details", &lines, 180.0);
                    }
                    ui.add_space(space::M);
                    if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape)) {
                        finish = true;
                    }
                }
            }
        });
        if confirm {
            self.confirm_path_change(ctx);
        } else if restart {
            self.restart_for_library_move(ctx);
        }
        if finish {
            self.settings_win.change = None;
            // Nach Umzug/Löschen stimmt die Belegung nicht mehr (Modellordner evtl. neu)
            self.settings_win.usage_shown = false;
        }
    }

    fn confirm_path_change(&mut self, ctx: &egui::Context) {
        let others = self.settings_win.others.clone();
        let Some(c) = &mut self.settings_win.change else { return };
        if c.kind == Kind::Library {
            if others.contains(&"fotoSync") {
                if let Err(e) = relocate::request_fotosync_quit() {
                    c.stage = Stage::Done(Done { ok: false, text: tr!("fotoSync ließ sich nicht anhalten: {e}", e), details: Vec::new() });
                    return;
                }
                c.stage = Stage::WaitFotosync { since: Instant::now() };
            } else {
                self.restart_for_library_move(ctx);
            }
            return;
        }
        // Cache, Modelle, Protokolle: zuerst umstellen (neue Dateien landen gleich am neuen Ort),
        // dann die vorhandenen im Hintergrund verschieben bzw. den alten Cache löschen.
        let (kind, from, to, take) = (c.kind, c.from.clone(), c.to.clone(), c.take_files);
        let mut cfg = paths::config();
        cfg.set(kind, Some(to.clone()), &paths::default_dir(kind));
        if let Err(e) = paths::save_config(&cfg) {
            c.stage = Stage::Done(Done { ok: false, text: tr!("Einstellung nicht gespeichert: {e}", e = format!("{e:#}")), details: Vec::new() });
            return;
        }
        log::info!("{} verlegt: {} → {}", kind.label(), from.display(), to.display());
        let progress = Arc::new(Mutex::new((0u64, 0u64)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        {
            let (progress, cancel, ctx) = (progress.clone(), cancel.clone(), ctx.clone());
            std::thread::spawn(move || {
                fotocore::os::background_thread();
                let done = move_files(kind, &from, &to, take, &cancel, &progress);
                let _ = tx.send(done);
                ctx.request_repaint();
            });
        }
        c.stage = Stage::Running { progress, cancel, rx };
    }

    /// Datenbank-Umzug vormerken und fotoLib neu starten (der neue Prozess zieht vor dem
    /// Öffnen der Datenbank um, siehe `main.rs`).
    fn restart_for_library_move(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.settings_win.change else { return };
        let restart_fotosync = matches!(c.stage, Stage::WaitFotosync { .. });
        let res = relocate::schedule_library_move(c.to.clone(), c.use_existing, restart_fotosync).and_then(|_| {
            let exe = std::env::current_exe()?;
            std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn()?;
            Ok(())
        });
        match res {
            Ok(()) => {
                log::info!("Datenbank-Umzug nach {} vorgemerkt, fotoLib startet neu", c.to.display());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => {
                // Vormerker zurücknehmen, sonst zöge der nächste Start unerwartet um
                let mut cfg = paths::config();
                cfg.pending_library_move = None;
                let _ = paths::save_config(&cfg);
                if restart_fotosync {
                    relocate::start_fotosync();
                }
                c.stage = Stage::Done(Done { ok: false, text: tr!("Neustart nicht möglich: {e}", e = format!("{e:#}")), details: Vec::new() });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Screenshot-Hook
    // -----------------------------------------------------------------------

    /// Test: `FOTORATING_SETTINGS_SHOTS=<ordner>` öffnet das Einstellungsfenster, nimmt
    /// `1-allgemein.png`, `2-pfade.png` (mit fertig gezählter Belegung), `2b-modelle.png`
    /// (Abschnitt „KI-Modelle“ nach „Prüfen“ – lädt nichts herunter; Modellordner über
    /// `FOTOFACES_MODELS` auf Testkopien lenken), `2c-modelle-loeschen.png` (Rückfrage zu
    /// übrigen Dateien, nur wenn welche da sind, z. B. eine `<modell>.part`), `3-umzug-cache.png` (Rückfrage für einen Cache-Umzug
    /// nach `FOTORATING_SETTINGS_SHOTS_TARGET` bzw. `<ordner>\ziel`), `4-umzug-db.png`
    /// (Rückfrage Datenbank) und `5-backups.png` auf und beendet das Programm. Mit
    /// `FOTORATING_SETTINGS_SHOTS_RUN=1` wird der Cache-Umzug ausgeführt (`3b-umzug-fertig.png`)
    /// – nur mit eigener `APPDATA`/`LOCALAPPDATA` und Testdaten verwenden!
    fn run_settings_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::AtomicU32;
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<Instant>> = Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_SETTINGS_SHOTS").map(PathBuf::from) else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let target = std::env::var_os("FOTORATING_SETTINGS_SHOTS_TARGET").map(PathBuf::from).unwrap_or_else(|| dir.join("ziel"));
        let run = std::env::var_os("FOTORATING_SETTINGS_SHOTS_RUN").is_some();
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        let step = STEP.load(Ordering::SeqCst);
        let checked = self.settings_win.change.as_ref().is_some_and(|c| c.check.is_some());
        let done = self.settings_win.change.as_ref().is_some_and(|c| matches!(c.stage, Stage::Done(_)));
        let counted = self.settings_win.usage_shown && self.settings_win.usage.iter().all(Option::is_some);
        let mut next = || {
            *at = Some(Instant::now());
            STEP.store(step + 1, Ordering::SeqCst);
        };
        match step {
            0 if t > 2.5 => {
                self.open_settings(Tab::General);
                next();
            }
            1 if t > 1.0 => {
                shot(ctx, dir.join("1-allgemein.png"));
                next();
            }
            2 if t > 1.0 => {
                self.settings_win.tab = Tab::Paths;
                next();
            }
            // Belegung fertig gezählt
            3 if counted && t > 1.0 => {
                shot(ctx, dir.join("2-pfade.png"));
                next();
            }
            // KI-Modelle: Prüfsummen rechnen (kein Download), dann zum Abschnitt rollen
            4 if t > 0.5 => {
                self.settings_models_check(ctx);
                next();
            }
            5 if self.settings_models_idle() && t > 1.0 => {
                self.settings_models_scroll();
                next();
            }
            6 if t > 1.0 => {
                shot(ctx, dir.join("2b-modelle.png"));
                next();
            }
            7 if t > 0.5 => {
                // Rückfrage nur, wenn es übrige Dateien gibt (z. B. eine `.part` im Testordner)
                let ask = self.settings_models_ask_delete();
                next();
                if !ask {
                    STEP.store(step + 2, Ordering::SeqCst);
                }
            }
            8 if t > 1.0 => {
                shot(ctx, dir.join("2c-modelle-loeschen.png"));
                next();
            }
            9 if t > 1.0 => {
                self.settings_models_close_dialog();
                self.start_path_change(Kind::Previews, target.join("previews"));
                next();
            }
            10 if checked && t > 1.0 => {
                shot(ctx, dir.join("3-umzug-cache.png"));
                next();
            }
            11 if t > 1.0 => {
                if run {
                    self.confirm_path_change(ctx);
                }
                next();
            }
            12 if (!run || done) && t > 1.0 => {
                if run {
                    shot(ctx, dir.join("3b-umzug-fertig.png"));
                }
                next();
            }
            13 if t > 1.0 => {
                self.settings_win.change = None;
                self.start_path_change(Kind::Library, target.join("db"));
                next();
            }
            14 if checked && t > 1.5 => {
                shot(ctx, dir.join("4-umzug-db.png"));
                next();
            }
            15 if t > 1.0 => {
                self.settings_win.change = None;
                self.settings_win.tab = Tab::Backups;
                next();
            }
            16 if t > 1.5 => {
                shot(ctx, dir.join("5-backups.png"));
                next();
            }
            17 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

/// Verschiebt bzw. löscht (nur Cache) die vorhandenen Dateien nach dem Umstellen.
fn move_files(kind: Kind, from: &Path, to: &Path, take: bool, cancel: &AtomicBool, progress: &Mutex<(u64, u64)>) -> Done {
    if !take {
        if kind == Kind::Previews {
            let n = relocate::delete_cache(from);
            return Done { ok: true, text: tr!("Umgestellt. Alter Cache gelöscht ({n} Dateien); Vorschauen entstehen neu, sobald sie gebraucht werden.", n), details: Vec::new() };
        }
        return Done { ok: true, text: tr!("Umgestellt. Die bisherigen Dateien bleiben in {path}.", path = from.display()), details: Vec::new() };
    }
    match relocate::move_dir_contents(kind, from, to, &|| cancel.load(Ordering::Relaxed), &mut |d, t| {
        *progress.lock().unwrap_or_else(|e| e.into_inner()) = (d, t);
    }) {
        Ok(r) => {
            let mut text = tr!("Umgestellt. {n} Dateien ({size}) verschoben.", n = r.moved, size = bytes(r.bytes));
            if r.cancelled {
                text.push_str(tr!(" Abgebrochen – die übrigen Dateien liegen noch am alten Ort."));
            }
            if !r.skipped.is_empty() {
                text.push_str(&tr!(" {n} Dateien blieben am alten Ort (siehe unten) – nichts ging verloren.", n = r.skipped.len()));
            }
            if kind == Kind::Logs {
                text.push_str(tr!(" Laufende Programme schreiben bis zu ihrem nächsten Start in den alten Ordner."));
            }
            let mut details = r.skipped;
            details.truncate(200);
            Done { ok: true, text, details }
        }
        Err(e) => Done { ok: false, text: tr!("Umgestellt, aber die Dateien wurden nicht verschoben: {e}", e = format!("{e:#}")), details: Vec::new() },
    }
}

pub(super) fn shot(ctx: &egui::Context, path: PathBuf) {
    ctx.request_screenshot(move |img| {
        let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
        let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
    });
}
