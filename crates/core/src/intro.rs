//! Einführung beim ersten Start von fotoLib und fotoSync (Feature `ui`).
//!
//! Erklärt kurz die Programme und führt Schritt für Schritt durch drei Einrichtungen: erster
//! Sync (Katalogordner, Namensschema), erstes Backup (Zielplatte) und erster Library-Ordner.
//! Jeder Schritt lässt sich überspringen, vor und zurück geht immer. Gespeichert wird beim
//! „Weiter“ eines Schritts: Sync und Backup in die fotoSync-Konfiguration
//! ([`crate::sync_config`]), den Library-Ordner nimmt das Programm aus [`Outcome::Finished`]
//! auf (fotoLib liest ihn gleich ein, fotoSync trägt ihn mit [`add_library_root`] ein).
//!
//! Gezeigt wird sie nur, solange keine Konfiguration (fotoSync) bzw. kein Library-Ordner
//! (fotoLib) existiert und sie nicht abgeschlossen wurde ([`done`], Merker
//! `%APPDATA%\fotoSync\intro-done`). Über die Hilfe lässt sie sich jederzeit erneut öffnen.
//! Das Zeichnen übernimmt [`Intro::ui`] in einer beliebigen Fläche: fotoLib zeigt sie als
//! Dialog, fotoSync in einem eigenen Fenster (`fotosync --ui intro`).

use std::path::{Path, PathBuf};

use egui::{Color32, RichText, Vec2};

use crate::backup_state::{self as bs, DriveInfo};
use crate::sync_config::{self as sc, BackupPair, Config};
use crate::theme::{color, font, radius, signal, space};
use crate::ui_kit::{c, placeholder_field, text_field};
use crate::{i18n, tk, tr};

/// Für welches Programm die Einführung läuft (Texte am Ende, Hilfe-Seite).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Lib,
    Sync,
}

/// Schritte der Einführung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Welcome,
    Sync,
    Backup,
    Library,
    Done,
}

impl Step {
    pub const ALL: [Step; 5] = [Step::Welcome, Step::Sync, Step::Backup, Step::Library, Step::Done];

    fn label(self) -> &'static str {
        match self {
            Step::Welcome => tk!("Willkommen"),
            Step::Sync => tk!("Erster Sync"),
            Step::Backup => tk!("Backup"),
            Step::Library => tk!("Library"),
            Step::Done => tk!("Fertig"),
        }
    }

    fn index(self) -> usize {
        Step::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }
}

/// Ergebnis eines Frames.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Läuft weiter.
    Open,
    /// Abgeschlossen (oder geschlossen). `library`: aufzunehmender Ordner, `open_help`: Hilfe zeigen.
    Finished { library: Option<PathBuf>, open_help: bool },
}

/// Ordnerschema für den Katalog (Teil hinter dem Katalogordner).
const SCHEMES: [(&str, &str); 3] = [
    (tk!("Jahr \\ Monat \\ Tag mit Ereignis"), "{date:yyyy}\\{date:mm}\\{date:yyyymmdd}[_{event}]"),
    (tk!("Jahr \\ Tag mit Ereignis"), "{date:yyyy}\\{date:yyyymmdd}[_{event}]"),
    (tk!("Jahr \\ Jahr-Monat"), "{date:yyyy}\\{date:yyyy-mm}"),
];
const DEFAULT_FILE_NAME: &str = "{date:yyyymmdd}_{date:hhnnss}_{name}";

/// Merker „Einführung abgeschlossen“.
fn done_path() -> PathBuf {
    crate::paths::app_dir().join("intro-done")
}

/// Wurde die Einführung schon abgeschlossen (in fotoLib oder fotoSync)?
pub fn done() -> bool {
    done_path().exists()
}

/// Einführung als abgeschlossen merken.
pub fn mark_done() {
    let _ = std::fs::create_dir_all(crate::paths::app_dir());
    if let Err(e) = std::fs::write(done_path(), b"1") {
        log::warn!("Einführung merken: {e}");
    }
}

/// Library-Ordner in die Datenbank eintragen (fotoSync; fotoLib liest ihn beim Öffnen ein).
pub fn add_library_root(path: &Path) -> anyhow::Result<()> {
    let lib = crate::library::Library::open_default()?;
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    lib.conn.execute("INSERT OR IGNORE INTO roots (path, added) VALUES (?1, ?2)", rusqlite::params![path.to_string_lossy(), now])?;
    Ok(())
}

/// Zustand der Einführung.
pub struct Intro {
    app: App,
    step: Step,
    /// Nur die Begrüßung (fotoLib, wenn schon eingerichtet).
    welcome_only: bool,
    // Sync
    catalog: String,
    scheme: usize,
    folder_tail: String,
    file_name: String,
    /// „Aus Originalnamen entfernen“, ein Muster je Zeile.
    patterns: String,
    videos: String,
    sync_saved: Option<String>,
    // Backup
    drives: Vec<DriveInfo>,
    drive: Option<String>,
    backup_folder: String,
    backup_saved: Option<String>,
    // Library
    library: String,
    library_chosen: Option<PathBuf>,
    error: Option<String>,
}

impl Intro {
    /// Vollständige Einführung; Vorgaben aus der vorhandenen Konfiguration.
    pub fn new(app: App) -> Intro {
        let cfg = Config::load().unwrap_or_default();
        let root = catalog_root(&cfg.photo_folder);
        let tail = cfg.photo_folder.get(root.len()..).unwrap_or_default().trim_start_matches('\\').to_string();
        let scheme = SCHEMES.iter().position(|(_, s)| *s == tail).unwrap_or(SCHEMES.len());
        let videos = catalog_root(&cfg.video_folder);
        let suggested = default_catalog();
        // Die eingebaute Vorgabe passt selten: einen Ordner unter „Bilder“ vorschlagen
        let fresh = cfg.photo_folder == Config::default().photo_folder;
        let catalog = if fresh { suggested } else { root };
        Intro {
            app,
            step: Step::Welcome,
            welcome_only: false,
            videos: if fresh { String::new() } else if videos == catalog { String::new() } else { videos },
            library: catalog.clone(),
            catalog,
            scheme: if fresh { 0 } else { scheme },
            folder_tail: tail,
            file_name: if fresh || cfg.file_name.trim().is_empty() { DEFAULT_FILE_NAME.into() } else { cfg.file_name },
            patterns: if fresh { crate::naming::default_remove_patterns() } else { cfg.remove_patterns }.join("\n"),
            sync_saved: None,
            drives: Vec::new(),
            drive: None,
            backup_folder: "fotoBackup".into(),
            backup_saved: None,
            library_chosen: None,
            error: None,
        }
    }

    /// Nur die Begrüßung mit Überblick und „Hilfe öffnen“ (fotoLib ist schon eingerichtet).
    pub fn welcome_only(app: App) -> Intro {
        Intro { welcome_only: true, ..Intro::new(app) }
    }

    /// Zu einem Schritt springen (Screenshot-Hooks).
    pub fn set_step(&mut self, n: usize) {
        self.step = Step::ALL[n.min(Step::ALL.len() - 1)];
        if self.step == Step::Backup {
            self.drives = bs::list_drives();
        }
    }

    /// Kennung des Vorlagenfelds für Ordner (Screenshot-Hooks: Platzhalter-Liste öffnen).
    pub const FOLDER_FIELD: &'static str = "intro-folder";
    /// Kennung des Vorlagenfelds für den Dateinamen (Screenshot-Hooks).
    pub const FILE_FIELD: &'static str = "intro-file";

    /// Zeichnet die Einführung in `ui` (verfügbare Breite).
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Outcome {
        if self.welcome_only {
            return self.ui_welcome_only(ui);
        }
        let mut out = Outcome::Open;
        self.stepper(ui);
        ui.add_space(space::M);
        let footer_h = 44.0;
        let body_h = (ui.available_height() - footer_h).max(120.0);
        egui::ScrollArea::vertical().id_salt("intro-body").max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match self.step {
                Step::Welcome => self.page_welcome(ui),
                Step::Sync => self.page_sync(ui),
                Step::Backup => self.page_backup(ui),
                Step::Library => self.page_library(ui),
                Step::Done => self.page_done(ui),
            }
            if let Some(e) = &self.error {
                ui.add_space(space::S);
                ui.colored_label(c(signal::REJECT), e);
            }
        });
        ui.add_space(space::S);
        ui.separator();
        ui.horizontal(|ui| {
            let idx = self.step.index();
            if ui.add_enabled(idx > 0, egui::Button::new(tr!("Zurück"))).clicked() {
                self.error = None;
                self.set_step(idx - 1);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match self.step {
                    Step::Done => {
                        if ui.add(primary(tr!("Fertig"))).clicked() {
                            out = self.finish(false);
                        }
                        if ui.button(tr!("Hilfe öffnen")).on_hover_text(tr!("Anleitung mit Bildern zu allen Funktionen (offline)")).clicked() {
                            out = self.finish(true);
                        }
                    }
                    Step::Welcome => {
                        if ui.add(primary(tr!("Einrichten"))).clicked() {
                            self.set_step(1);
                        }
                        if ui.button(tr!("Später")).on_hover_text(tr!("Einführung schließen. Später über die Hilfe wieder aufrufbar.")).clicked() {
                            out = self.finish(false);
                        }
                    }
                    _ => {
                        if ui.add(primary(tr!("Weiter"))).clicked() && self.save_step() {
                            self.set_step(idx + 1);
                        }
                        if ui.button(tr!("Überspringen")).on_hover_text(tr!("Diesen Schritt auslassen – er lässt sich später in den Einstellungen nachholen.")).clicked() {
                            self.error = None;
                            if self.step == Step::Library {
                                self.library_chosen = None;
                            }
                            self.set_step(idx + 1);
                        }
                    }
                }
            });
        });
        out
    }

    /// Schrittanzeige oben: 1 Willkommen · 2 Erster Sync …
    fn stepper(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (i, s) in Step::ALL.iter().enumerate() {
                let current = *s == self.step;
                let past = *s < self.step;
                let fill = if current { c(signal::INFO) } else if past { c(color::SURFACE_ACTIVE) } else { c(color::SURFACE) };
                let text_col = if current { Color32::WHITE } else if past { c(color::TEXT) } else { c(color::TEXT_MUTED) };
                let r = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(radius::PILL as u8)
                    .inner_margin(egui::Margin::symmetric(space::M as i8, space::XS as i8))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(format!("{}  {}", i + 1, i18n::t(s.label()))).color(text_col).size(font::CAPTION)).selectable(false));
                    })
                    .response
                    .interact(egui::Sense::click());
                // Zurückspringen zu erledigten Schritten
                if past && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.error = None;
                    self.set_step(i);
                }
            }
        });
    }

    fn heading(ui: &mut egui::Ui, text: &str) {
        ui.label(RichText::new(text).size(font::TITLE).strong());
        ui.add_space(space::XS);
    }

    fn muted(ui: &mut egui::Ui, text: &str) {
        ui.label(RichText::new(text).color(c(color::TEXT_MUTED)));
    }

    fn feature(ui: &mut egui::Ui, title: &str, text: &str) {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(96.0, 0.0), egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                ui.set_min_width(96.0);
                ui.label(RichText::new(title).strong().color(c(signal::INFO)));
            });
            ui.add(egui::Label::new(text).wrap());
        });
        ui.add_space(space::XS);
    }

    fn page_welcome(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, tr!("Willkommen bei fotoBench"));
        Self::muted(ui, tr!("Drei Programme, die zusammenarbeiten:"));
        ui.add_space(space::S);
        Self::feature(ui, "fotoSync", tr!("Läuft im Infobereich. Kopiert Fotos und Videos von der SD-Karte in den Katalog – Byte für Byte geprüft, erst dann wird auf der Karte gelöscht – und sichert den Katalog auf externe Platten."));
        Self::feature(ui, "fotoLib", tr!("Fotos sichten, vergleichen und bewerten, Alben, Personen, Duplikate und Umsortieren. Bewertungen landen in XMP-Dateien neben den Fotos und sind in Lightroom, digiKam und DxO lesbar."));
        Self::feature(ui, "fotoViewer", tr!("Schneller Bildbetrachter, auch als Windows-Bildbetrachter eintragbar."));
        ui.add_space(space::M);
        Self::muted(ui, tr!("In drei kurzen Schritten: wohin die Fotos von der SD-Karte gehen, wo das Backup liegt und welche Ordner fotoLib zeigt. Jeder Schritt lässt sich überspringen."));
    }

    fn ui_welcome_only(&mut self, ui: &mut egui::Ui) -> Outcome {
        let mut out = Outcome::Open;
        self.page_welcome(ui);
        ui.add_space(space::M);
        ui.horizontal(|ui| {
            if ui.add(primary(tr!("Hilfe öffnen"))).on_hover_text(tr!("Anleitung mit Bildern zu allen Funktionen (offline)")).clicked() {
                out = self.finish(true);
            }
            if ui.button(tr!("Später")).on_hover_text(tr!("Einführung schließen. Später über die Hilfe wieder aufrufbar.")).clicked() {
                out = self.finish(false);
            }
        });
        out
    }

    /// Vollständige Vorlage für Fotos.
    fn photo_template(&self) -> String {
        let tail = SCHEMES.get(self.scheme).map(|(_, s)| s.to_string()).unwrap_or_else(|| self.folder_tail.clone());
        join(&sc::clean_folder(&self.catalog), &tail)
    }

    fn video_template(&self) -> String {
        let tail = SCHEMES.get(self.scheme).map(|(_, s)| s.to_string()).unwrap_or_else(|| self.folder_tail.clone());
        let root = if self.videos.trim().is_empty() { sc::clean_folder(&self.catalog) } else { sc::clean_folder(&self.videos) };
        join(&root, &tail)
    }

    fn page_sync(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, tr!("Erster Sync: wohin mit den Fotos?"));
        Self::muted(ui, tr!("Steckt eine SD-Karte, kopiert fotoSync die Fotos in den Katalogordner und sortiert sie nach Aufnahmedatum ein."));
        ui.add_space(space::M);
        let w = ui.available_width();
        egui::Grid::new("intro-sync").num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
            ui.label(tr!("Katalogordner:"));
            ui.horizontal(|ui| {
                ui.add(text_field(&mut self.catalog).hint_text(tr!("z. B. D:\\Fotos\\Katalog")).desired_width((w - 260.0).max(200.0)));
                if ui.button(tr!("Wählen …")).clicked()
                    && let Some(f) = rfd::FileDialog::new().set_title(tr!("Katalogordner wählen")).pick_folder()
                {
                    self.catalog = f.display().to_string();
                }
            });
            ui.end_row();
            ui.label(tr!("Ordner darin:"));
            ui.vertical(|ui| {
                for (i, (label, scheme)) in SCHEMES.iter().enumerate() {
                    // Auswahl hervorgehoben (Radioknöpfe sind auf der Dialogfläche kaum zu sehen)
                    ui.selectable_value(&mut self.scheme, i, format!("{}   {}", i18n::t(label), scheme))
                        .on_hover_text(*scheme);
                }
                ui.selectable_value(&mut self.scheme, SCHEMES.len(), tr!("Eigenes Schema:"));
                if self.scheme == SCHEMES.len() {
                    placeholder_field(ui, Self::FOLDER_FIELD, &mut self.folder_tail, (w - 180.0).max(240.0));
                }
            });
            ui.end_row();
            ui.label(tr!("Dateiname:"));
            ui.horizontal(|ui| {
                placeholder_field(ui, Self::FILE_FIELD, &mut self.file_name, (w - 230.0).max(240.0));
                ui.label(RichText::new(".{ext}").color(c(color::TEXT_MUTED)));
            });
            ui.end_row();
            ui.vertical(|ui| {
                ui.add_space(space::XS);
                ui.label(tr!("Aus Originalnamen\nentfernen:")).on_hover_text(tr!("Was hier passt, fehlt im Platzhalter {name}.", name = "{name}"));
            });
            ui.vertical(|ui| {
                crate::ui_kit::remove_patterns_editor(ui, &mut self.patterns, (w - 230.0).max(240.0));
            });
            ui.end_row();
            ui.label(tr!("Videos:"));
            ui.add(text_field(&mut self.videos).hint_text(tr!("leer = im Katalogordner wie Fotos")).desired_width((w - 180.0).max(200.0)))
                .on_hover_text(tr!("Eigener Ordner für Videos, darin dasselbe Schema wie bei den Fotos."));
            ui.end_row();
        });
        ui.add_space(space::S);
        ui.label(RichText::new(tr!("„{b}“ im Feld tippen zeigt alle Platzhalter mit Erklärung.", b = '{')).size(font::SMALL).color(c(color::TEXT_MUTED)));
        ui.add_space(space::M);
        ui.label(RichText::new(tr!("Beispiel")).strong());
        let ex = naming_example(&self.photo_template(), &self.file_name, "RAF");
        match ex {
            Ok(p) => ui.label(RichText::new(p).monospace()),
            Err(e) => ui.colored_label(c(signal::REJECT), e),
        };
        if let Some(s) = &self.sync_saved {
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Gespeichert: {what}", what = s)).color(c(signal::PICK)).size(font::SMALL));
        }
    }

    fn page_backup(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, tr!("Erstes Backup: zweite Kopie auf einer Platte"));
        Self::muted(ui, tr!("fotoSync sichert den Katalog automatisch, sobald die Platte angesteckt ist. Was im Katalog gelöscht wird, verschwindet auf der Platte erst nach 30 Tagen."));
        ui.add_space(space::M);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Zielplatte")).strong());
            if ui.small_button(tr!("Aktualisieren")).on_hover_text(tr!("Platten neu suchen (z. B. nach dem Anstecken)")).clicked() {
                self.drives = bs::list_drives();
            }
        });
        if self.drives.is_empty() {
            ui.colored_label(c(signal::WARNING), tr!("Keine externe Platte gefunden. Platte anstecken und „Aktualisieren“ – oder diesen Schritt überspringen."));
        }
        let catalog_drive = self.catalog.get(..2).map(|s| s.to_ascii_uppercase());
        for d in &self.drives {
            let same = catalog_drive.as_deref().is_some_and(|cd| d.root.to_ascii_uppercase().starts_with(cd));
            let mut text = d.text();
            if same {
                text.push_str(&format!("  – {}", tr!("hier liegt der Katalog")));
            }
            ui.add_enabled_ui(!same, |ui| {
                ui.selectable_value(&mut self.drive, Some(d.root.clone()), text);
            });
        }
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            ui.label(tr!("Ordner auf der Platte:"));
            ui.add(text_field(&mut self.backup_folder).desired_width(200.0));
        });
        ui.add_space(space::S);
        let source = self.backup_source();
        Self::muted(ui, &tr!("Gesichert wird: {src}", src = if source.is_empty() { tr!("(kein Katalogordner)").to_string() } else { source }));
        if let Some(s) = &self.backup_saved {
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Gespeichert: {what}", what = s)).color(c(signal::PICK)).size(font::SMALL));
        }
    }

    fn backup_source(&self) -> String {
        let c = sc::clean_folder(&self.catalog);
        if !c.is_empty() {
            return c;
        }
        catalog_root(&Config::load().unwrap_or_default().photo_folder)
    }

    fn page_library(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, tr!("Library: welche Ordner zeigt fotoLib?"));
        Self::muted(ui, tr!("fotoLib liest den Ordner samt Unterordnern ein und zeigt die Fotos zum Sichten und Bewerten. Weitere Ordner kommen später über „+ Ordner“ dazu."));
        ui.add_space(space::M);
        let w = ui.available_width();
        ui.horizontal(|ui| {
            ui.label(tr!("Ordner:"));
            ui.add(text_field(&mut self.library).hint_text(tr!("z. B. D:\\Fotos\\Katalog")).desired_width((w - 180.0).max(200.0)));
            if ui.button(tr!("Wählen …")).clicked()
                && let Some(f) = rfd::FileDialog::new().set_title(tr!("Library-Ordner wählen")).pick_folder()
            {
                self.library = f.display().to_string();
            }
        });
        if sc::clean_folder(&self.library).eq_ignore_ascii_case(&sc::clean_folder(&self.catalog)) {
            ui.add_space(space::XS);
            Self::muted(ui, tr!("Das ist der Katalogordner: neue Fotos von der SD-Karte erscheinen so gleich in fotoLib."));
        }
    }

    fn page_done(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, tr!("Fertig eingerichtet"));
        let lib = self.library_chosen.as_ref().map(|p| p.display().to_string());
        let rows = [(tr!("Sync"), self.sync_saved.clone()), (tr!("Backup"), self.backup_saved.clone()), (tr!("Library"), lib.clone())];
        egui::Grid::new("intro-done").num_columns(3).spacing([space::M, space::S]).show(ui, |ui| {
            for (title, val) in &rows {
                let (mark, col) = if val.is_some() { ("✔", c(signal::PICK)) } else { ("–", c(color::TEXT_MUTED)) };
                ui.label(RichText::new(mark).color(col));
                ui.label(RichText::new(*title).strong());
                match val {
                    Some(v) => ui.label(v),
                    None => ui.label(RichText::new(tr!("übersprungen")).color(c(color::TEXT_MUTED))),
                };
                ui.end_row();
            }
        });
        ui.add_space(space::M);
        match self.app {
            App::Sync => Self::muted(ui, tr!("fotoSync läuft im Infobereich (Tray) und meldet sich, sobald eine SD-Karte steckt. Einstellungen und Verlauf über einen Klick auf das Symbol.")),
            App::Lib if lib.is_some() => Self::muted(ui, tr!("fotoLib liest den Library-Ordner jetzt im Hintergrund ein. Die Tastenkürzel zeigt „?“ oben rechts.")),
            App::Lib => Self::muted(ui, tr!("Ordner kommen jederzeit über „+ Ordner“ oben rechts in die Library. Die Tastenkürzel zeigt „?“.")),
        }
        ui.add_space(space::XS);
        Self::muted(ui, tr!("Die Einführung lässt sich über die Hilfe jederzeit wieder öffnen."));
    }

    /// Speichert den aktuellen Schritt. `false` bei Fehler (wird angezeigt).
    fn save_step(&mut self) -> bool {
        self.error = None;
        let r = match self.step {
            Step::Sync => self.save_sync(),
            Step::Backup => self.save_backup(),
            Step::Library => self.save_library(),
            _ => Ok(()),
        };
        match r {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    fn save_sync(&mut self) -> Result<(), String> {
        let catalog = sc::clean_folder(&self.catalog);
        if catalog.is_empty() || !Path::new(&catalog).is_absolute() {
            return Err(tr!("Bitte einen vollständigen Katalogordner angeben, z. B. D:\\Fotos\\Katalog.").into());
        }
        let (photo, video, file) = (self.photo_template(), self.video_template(), self.file_name.trim().to_string());
        naming_example(&photo, &file, "RAF").map_err(|e| tr!("Vorlage ungültig: {e}", e))?;
        naming_example(&video, &file, "MOV").map_err(|e| tr!("Vorlage ungültig: {e}", e))?;
        let patterns: Vec<String> = self.patterns.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        crate::naming::compile_patterns(&patterns)?;
        Config::update(|c| {
            c.photo_folder = photo;
            c.video_folder = video;
            c.file_name = file;
            c.remove_patterns = patterns;
        })
        .map_err(|e| tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")))?;
        // Ordner gleich anlegen: das Backup braucht eine vorhandene Quelle
        if let Err(e) = std::fs::create_dir_all(&catalog) {
            log::warn!("Katalogordner {catalog} anlegen: {e}");
        }
        self.sync_saved = Some(catalog.clone());
        if self.library.trim().is_empty() {
            self.library = catalog;
        }
        Ok(())
    }

    fn save_backup(&mut self) -> Result<(), String> {
        let Some(root) = self.drive.clone() else {
            return Err(tr!("Bitte eine Platte wählen – oder „Überspringen“.").into());
        };
        let source = self.backup_source();
        if source.is_empty() || !Path::new(&source).is_dir() {
            return Err(tr!("Der Katalogordner „{src}“ fehlt. Bitte im Schritt „Erster Sync“ angeben.", src = source));
        }
        let folder = self.backup_folder.trim().trim_matches(['\\', '/']).to_string();
        if folder.is_empty() || folder.contains(':') {
            return Err(tr!("Bitte einen Ordnernamen auf der Platte angeben, z. B. fotoBackup.").into());
        }
        let d = self.drives.iter().find(|d| d.root == root).cloned();
        let letter = root.trim_end_matches(['\\', '/']).to_string();
        let mut p = BackupPair { id: sc::new_pair_id(), name: tr!("Katalog").into(), source: source.clone(), target_folder: folder.clone(), ..Default::default() };
        p.drive_label = d.as_ref().map(|d| d.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| letter.clone());
        match d.and_then(|d| d.id) {
            // Schon eine Backup-Platte: direkt verknüpfen
            Some(id) => p.drive_id = id,
            // Neue Platte: fotoSync markiert und verknüpft sie beim nächsten Erkennen
            None => p.bind_drive_letter = letter.clone(),
        }
        Config::update(|c| {
            // Gleiches Ziel schon eingerichtet (Einführung zweimal): nicht doppelt anlegen
            let exists = c.backups.iter().any(|b| {
                b.target_folder.eq_ignore_ascii_case(&p.target_folder)
                    && ((!p.drive_id.is_empty() && b.drive_id == p.drive_id) || (!p.bind_drive_letter.is_empty() && b.bind_drive_letter.eq_ignore_ascii_case(&p.bind_drive_letter)))
            });
            if !exists {
                c.backups.push(p.clone());
            }
            c.backup_setup_offered = true;
        })
        .map_err(|e| tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")))?;
        self.backup_saved = Some(format!("{letter}\\{folder}"));
        Ok(())
    }

    fn save_library(&mut self) -> Result<(), String> {
        let dir = PathBuf::from(sc::clean_folder(&self.library));
        if !dir.is_absolute() {
            return Err(tr!("Bitte einen vollständigen Ordner angeben.").into());
        }
        if !dir.is_dir() {
            std::fs::create_dir_all(&dir).map_err(|e| tr!("Ordner „{dir}“ fehlt und lässt sich nicht anlegen: {e}", dir = dir.display(), e))?;
        }
        self.library_chosen = Some(dir);
        Ok(())
    }

    fn finish(&mut self, open_help: bool) -> Outcome {
        mark_done();
        Outcome::Finished { library: self.library_chosen.take(), open_help }
    }

    /// Hilfe-Seite des Programms.
    pub fn help_page(&self) -> crate::help::Page {
        match self.app {
            App::Lib => crate::help::Page::Rating,
            App::Sync => crate::help::Page::Sync,
        }
    }
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).strong().color(Color32::WHITE)).fill(c(signal::INFO)).min_size(Vec2::new(96.0, 0.0))
}

/// Ordner + Teilpfad mit genau einem Trenner.
fn join(root: &str, tail: &str) -> String {
    let tail = tail.trim_start_matches(['\\', '/']);
    if root.is_empty() {
        tail.to_string()
    } else if tail.is_empty() {
        root.to_string()
    } else {
        format!("{}\\{tail}", root.trim_end_matches(['\\', '/']))
    }
}

/// Oberster fester Teil einer Vorlage (vor dem ersten Platzhalter oder `[`).
fn catalog_root(template: &str) -> String {
    template.split('\\').take_while(|p| !p.contains('{') && !p.contains('[')).collect::<Vec<_>>().join("\\")
}

/// Vorschlag für den Katalogordner: `<Bilder>\Katalog`.
fn default_catalog() -> String {
    let pics = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join("Pictures")).unwrap_or_else(|| PathBuf::from("C:\\Fotos"));
    pics.join("Katalog").display().to_string()
}

/// Beispielpfad (Ordner + Dateiname) mit den Beispielwerten aus `naming`.
fn naming_example(folder: &str, file: &str, ext: &str) -> Result<String, String> {
    let folder = crate::naming::tidy_path(&crate::naming::example(folder)?);
    let file = crate::naming::example(file)?;
    if file.trim().is_empty() {
        return Err(tr!("Der Dateiname ist leer.").into());
    }
    Ok(format!("{folder}\\{file}.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_and_roots() {
        assert_eq!(catalog_root(r"D:\Fotos\Katalog\{date:yyyy}\x"), r"D:\Fotos\Katalog");
        assert_eq!(join(r"D:\Fotos\", r"\{date:yyyy}"), r"D:\Fotos\{date:yyyy}");
        assert_eq!(join("", "a"), "a");
        let p = naming_example(&join(r"D:\Fotos", SCHEMES[0].1), DEFAULT_FILE_NAME, "RAF").unwrap();
        assert!(p.starts_with(r"D:\Fotos\2026\12\20261206_"), "{p}");
        assert!(p.ends_with("_DSCF0064.RAF"), "{p}");
        assert!(naming_example(r"D:\{foo}", DEFAULT_FILE_NAME, "RAF").is_err());
    }
}
