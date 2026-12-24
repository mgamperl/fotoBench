//! Oberfläche: Galerie, Großansicht (Lupe) und Vergleich.
//!
//! Hier stehen nur `App` mit Feldern und Start, ausgeblendete Quellen, kleine gemeinsame Helfer und
//! die Hauptschleife (`eframe::App::ui`). Alles andere liegt thematisch in Untermodulen, jeweils
//! als eigener `impl App`-Block:
//! - `load` (Quellen öffnen, Laden, `poll`), `rating` (Bewerten, Kontextmenü),
//!   `nav` (Blättern, Auswahl, Zoom), `keys` (Tastenkürzel)
//! - `top_bar`, `status_bar`, `sidebar` (Ordnerbaum), `grid` (Galerie),
//!   `image_view` (Einzelbild, Vergleich), `loupe` (Bedienelemente darüber), `info` (Info-Spalte),
//!   `quality_ui` (Qualitätsindikator, Qualitätswerte, Serie vergleichen; Hook `quality_shots`
//!   = `FOTORATING_QUALITY_SHOTS`)
//! - Dialoge und Fenster: `event_dialog`, `exif_dialog`, `folder_ops`, `face_folders`, `help`, `persons`, `albums`, `dups`, `resort`,
//!   `backup`, `broken`, `stats` …; `shots` ist der Screenshot-Hook `FOTORATING_SHOTS`,
//!   `compare_shots` prüft die Vergleichs-Tasten (`FOTORATING_COMPARE_SHOTS`), `select_shots` das
//!   Markieren mit Umschalt/Strg+Pfeil (`FOTORATING_SELECT_SHOTS`), `ai_shots` die
//!   KI-Bewertung (`FOTORATING_AI_SHOTS`), `scroll_shots` das Scrollen der Galerie beim
//!   Quellenwechsel (`FOTORATING_SCROLL_SHOTS`); `frame_log` misst Frame-Zeiten
//!   (`FOTORATING_FRAME_LOG`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, Key, Margin, Pos2, Rect, TextureHandle, Vec2,
};
use fotocore::theme::{font, radius, size, space};
use fotocore::library::Library;
use fotocore::tr;
use fotocore::xmp::{ColorLabel, Labels, Pick};

use crate::config::Settings;
use crate::db::{FolderInfo, Group, ImportInfo, Source};
use crate::folder_tree;
use crate::loader::{Info, Job, Level, Loader};
use crate::style as st;
use crate::writer::Writer;

mod activity;
mod albums;
mod filters;
mod backup;
mod delete_marked;
mod dups;
mod batch_edit;
mod repair_win;
mod export;
mod info;
mod keywords;
mod loupe;
mod mark_folder;
mod marks;
mod mcp;
mod move_drag;
mod remove_folder;
mod exif_dialog;
mod face_folders;
mod folder_ops;
mod resort;
mod resort_select;
mod settings_win;
mod roots;
mod stats;
mod timeline;
mod date_pick;
mod broken;
mod looks;
mod video;
mod grid_layout;
mod load;
mod rating;
mod nav;
mod keys;
mod top_bar;
mod status_bar;
mod sidebar;
mod event_dialog;
mod grid;
mod image_view;
mod persons;
mod quality_ui;
mod recompute;
mod quality_shots;
mod shots;
mod compare_shots;
mod select_shots;
mod filmstrip;
mod open_shots;
mod ai_shots;
mod scroll_shots;
mod frame_log;
mod help;
mod update_shot;
mod intro;
mod photo_edit;
use albums::{AlbumDialog, Indexer, PathHints};

const GOLD: Color32 = st::RATING;
const PICK_GREEN: Color32 = st::PICK;
const REJECT_RED: Color32 = st::REJECT;
const DELETE_PURPLE: Color32 = st::DELETE;

pub fn run(start: Option<Source>, select: Option<PathBuf>) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title(crate::APP_NAME))
            .with_inner_size([1600.0, 1000.0])
            .with_min_inner_size([800.0, 500.0])
            .with_maximized(true)
            .with_icon(icon())),
        ..Default::default()
    };
    eframe::run_native(
        crate::APP_NAME,
        options,
        Box::new(move |cc| {
            st::apply(&cc.egui_ctx);
            Ok(Box::new(App::new(cc.egui_ctx.clone(), start, select).map_err(|e| format!("{e:#}"))?))
        }),
    )
}

/// Logo als Fenster- und Taskleistensymbol.
fn icon() -> egui::IconData {
    let n = 128;
    egui::IconData { rgba: crate::app_logo(n), width: n, height: n }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Grid,
    Loupe,
    Compare,
    /// Tab „Personen“ (Gesichter zuordnen)
    Persons,
    /// Tab „Duplikate“ (doppelte Fotos der ganzen Library)
    Duplicates,
    /// Tab „Aktivität“ (Verlauf der Änderungen, Rückgängig)
    Activity,
}

impl Mode {
    /// Eigener Reiter über die ganze Breite (ohne Ordnerliste, Infos und Filterleiste)
    fn is_tab(self) -> bool {
        matches!(self, Mode::Persons | Mode::Duplicates | Mode::Activity)
    }
}

/// Mindestgröße (Punkte) eines aufgezogenen Rahmens, damit darauf gezoomt wird.
const MARQUEE_MIN: f32 = 40.0;

/// Schnellfilter nach Bewertung (gemeinsam mit den dynamischen Alben).
type Filter = fotocore::album::LabelFilter;

/// Ansicht eines Bildes: `scale` = Bildschirmpixel je Bildpixel (None = einpassen),
/// `center` = sichtbare Mitte relativ zum Bild (0..1).
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    scale: Option<f32>,
    center: (f32, f32),
    /// Mitte folgt dem Fokuspunkt, sobald er bekannt ist.
    follow_focus: bool,
}

impl Default for View {
    fn default() -> Self {
        View { scale: None, center: (0.5, 0.5), follow_focus: false }
    }
}

/// Änderung an einer Ansicht, die im Vergleich auf die anderen übertragen wird.
enum ViewChange {
    /// Verschiebung in Bildschirmpixeln
    Pan(Vec2),
    /// Neue Zoomstufe (Mitte jeweils am Fokuspunkt bzw. unverändert)
    Zoom(Option<f32>),
    /// Klick am linken/rechten Rand im Einzelbild: blättern (nicht im Vergleich)
    Nav(i64),
}

struct TexEntry {
    tex: TextureHandle,
    used: u64,
}

#[derive(Default)]
struct TexCache {
    map: HashMap<(PathBuf, Level), TexEntry>,
    failed: HashMap<(PathBuf, Level), String>,
    frame: u64,
}

impl TexCache {
    fn get(&mut self, path: &Path, level: Level) -> Option<TextureHandle> {
        let frame = self.frame;
        self.map.get_mut(&(path.to_path_buf(), level)).map(|e| {
            e.used = frame;
            e.tex.clone()
        })
    }
    /// Geladen (oder fehlgeschlagen)? Eine geladene Textur gilt danach als in diesem Frame
    /// benutzt (gewünscht), damit der Cache sie zuletzt verdrängt.
    fn touch(&mut self, path: &Path, level: Level) -> bool {
        let k = (path.to_path_buf(), level);
        if let Some(e) = self.map.get_mut(&k) {
            e.used = self.frame;
            return true;
        }
        self.failed.contains_key(&k)
    }
    fn insert(&mut self, path: PathBuf, level: Level, tex: TextureHandle) {
        self.map.insert((path, level), TexEntry { tex, used: self.frame });
        let limit = match level {
            Level::Thumb => 600,
            Level::Screen => 14,
            Level::Full => 4,
        };
        // Erst zählen; beim Überschreiten gleich ein Zehntel Luft schaffen, damit nicht jeder
        // weitere Upload wieder alle Einträge sortiert
        if self.map.keys().filter(|(_, l)| *l == level).count() > limit {
            let mut of_level: Vec<(u64, PathBuf)> = self.map.iter().filter(|((_, l), _)| *l == level).map(|((p, _), e)| (e.used, p.clone())).collect();
            of_level.sort();
            let keep = limit - limit / 10;
            for (_, p) in of_level.iter().take(of_level.len().saturating_sub(keep.max(1))) {
                self.map.remove(&(p.clone(), level));
            }
        }
    }
    /// Alle Stufen einer Datei vergessen (Datei wurde überschrieben).
    fn forget(&mut self, path: &Path) {
        self.map.retain(|(p, _), _| p != path);
        self.failed.retain(|(p, _), _| p != path);
    }
    /// Beste geladene Stufe bis einschließlich `max`.
    fn best(&mut self, path: &Path, max: Level) -> Option<(TextureHandle, Level)> {
        for l in [Level::Full, Level::Screen, Level::Thumb] {
            if l <= max {
                if let Some(t) = self.get(path, l) {
                    return Some((t, l));
                }
            }
        }
        None
    }
}

/// Dialog „Ereignis zum Ordner hinzufügen/ändern“.
struct EventDialog {
    folder: PathBuf,
    /// Datum (bzw. ganzer Name bei Ordnern ohne Datum)
    base: String,
    event: String,
    original: String,
    /// Passender Video-Ordner und ob er mit umbenannt wird
    video: Option<PathBuf>,
    with_video: bool,
    suggestions: Vec<String>,
    error: Option<String>,
    focus: bool,
}

/// Ordner-Scan. Es läuft immer nur einer; weitere warten in der Reihenfolge der Anforderung.
struct Scan {
    root: PathBuf,
    started: bool,
    progress: Arc<Mutex<(usize, usize, bool, Option<String>)>>,
}

/// Gesicht im Einzelbild mit Beschriftung.
#[derive(Clone)]
struct LoupeFace {
    face: fotocore::faces::Face,
    label: String,
}

/// Auswahlrahmen in der Galerie (Koordinaten relativ zum Inhalt der Scrollfläche).
struct Marquee {
    start: egui::Pos2,
    /// Auswahl vor dem Ziehen (bei Strg/Umschalt), sonst leer
    base: HashSet<usize>,
    /// erst nach ein paar Pixeln Bewegung aktiv (sonst ein normaler Klick)
    active: bool,
}

/// Bis zu so vielen Aufnahmen werden Sidecars direkt geprüft, darüber im Hintergrund.
const SYNC_INLINE: usize = 3000;

struct App {
    lib: Library,
    loader: Loader,
    writer: Writer,
    settings: Settings,

    imports: Vec<ImportInfo>,
    folders: Vec<FolderInfo>,
    folder_tree: Vec<folder_tree::Node>,
    roots: Vec<PathBuf>,
    /// Ausgeblendete Ordner und Album-Aufnahmen (siehe `fotocore::hidden`)
    hidden: fotocore::hidden::Hidden,
    /// Dateien NSFW-markierter Aufnahmen (klein geschrieben): Vorschauen werden bei „NSFW
    /// ausblenden“ nirgends geladen, auch nicht in Duplikate/Umsortieren (siehe `marks`)
    nsfw_paths: HashSet<String>,
    /// Stichwort-Editoren (Info-Spalte, Kontextmenü)
    kw_info: keywords::KwEditor,
    kw_menu: keywords::KwEditor,
    folder_filter: String,
    stamp: (i64, i64, i64),
    last_poll: Instant,
    was_focused: bool,
    /// Sidecar-Abgleich großer Mengen im Hintergrund: geänderte Aufnahmen (Schlüssel,
    /// Bewertung, Stichwörter)
    label_sync: Option<std::sync::mpsc::Receiver<Vec<((String, String), Labels, ColorLabel, Vec<String>)>>>,

    source: Option<Source>,
    title: String,
    groups: Vec<Group>,
    view: Vec<usize>,
    cur: usize,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    filter: Filter,
    mode: Mode,
    /// Modus im letzten Frame – um das Öffnen des Einzelbilds zu erkennen
    last_mode: Mode,
    /// Beim Öffnen des Einzelbilds schon abgelehnte Aufnahmen (Schlüssel); werden mit
    /// „Abgelehnte überspringen“ beim Blättern ausgelassen
    loupe_skip: HashSet<(String, String)>,
    raw_mode: bool,
    loupe_view: View,
    cmp_items: Vec<usize>,
    cmp_views: Vec<View>,
    cmp_active: usize,
    /// Spalten des Vergleichs-Rasters im letzten Frame (für ↑/↓ zwischen den Reihen).
    cmp_cols: usize,
    /// Bild auf/ab im Einzelbild: eine Zoomstufe ein (`true`) oder aus, beim Zeichnen angewendet
    key_zoom: Option<bool>,
    /// Einzelbild wurde aus „Personen“ geöffnet: Esc/Enter führen dorthin zurück
    loupe_from_persons: bool,
    open_shots: Option<open_shots::OpenShots>,
    /// Filmstreifen unter Einzelbild und Vergleich
    strip: filmstrip::Strip,
    /// Ansicht, aus der der Vergleich geöffnet wurde (dorthin geht es beim Verlassen zurück)
    cmp_return: Mode,
    /// Zuletzt per Leertaste (Mitte) bzw. Strg+Leertaste (Fokuspunkte) gewählter Zoom
    cmp_zoom: Option<nav::CmpZoom>,
    linked: bool,

    tex: TexCache,
    infos: HashMap<PathBuf, Info>,
    /// Bearbeitung im Einzelbild (Zuschneiden, Ausrichten, Drehen, Spiegeln)
    editor: fotoedit::Editor,
    /// Datei, die gerade bearbeitet wird
    edit_path: Option<PathBuf>,
    /// Offene Rückfrage „Änderungen speichern?“
    edit_ask: Option<photo_edit::EditAsk>,
    /// Nach dem Speichern der Kopie fotoLib schließen
    edit_quit: bool,
    /// Aufnahmedaten fürs Info-Panel je Datei (einmal gelesen)
    shooting: HashMap<PathBuf, Option<fotocore::meta::Shooting>>,
    /// Gesichtersuche je Ordner samt Unterordnern: Schlüssel wie `folder_tree::key`
    /// → (Aufnahmen, davon untersucht); wird im Hintergrund berechnet
    face_scan: HashMap<String, (u32, u32)>,
    face_scan_rx: Option<std::sync::mpsc::Receiver<(HashMap<String, (u32, u32)>, HashMap<(String, String), u32>)>>,
    /// Gesichter ohne Namen je Aufnahme (Ordner, Stamm klein) – Markierung in der Galerie
    unnamed: HashMap<(String, String), u32>,
    /// Neu berechnen, sobald die laufende Berechnung fertig ist / frühestens dann
    face_scan_dirty: bool,
    face_scan_at: Option<Instant>,
    wanted: HashMap<Job, i64>,
    /// Foto-Pfad bzw. Ordner → Gruppen, für Ergebnisse der Qualitäts-Analyse
    group_index: load::GroupIndex,
    /// Serie → Gruppen, für den Rang in der Serie mit den aktuellen Bewertungen
    series_index: std::cell::RefCell<quality_ui::SeriesIndex>,

    grid_cols: usize,
    /// Zeilen der Galerie (mit Trennzeilen), vom letzten Frame
    grid_layout: grid_layout::GridLayout,
    grid_scroll: (f32, f32),
    /// Für welche Ansicht/Spalten das Galerie-Layout gebaut ist (nur bei Änderung neu bauen)
    grid_cache: grid_layout::CachedLayout,
    /// Ansicht ist nach Unterordnern gegliedert (Ordner mit Unterordnern, Einstellung `by_subfolder`)
    subfolder_view: bool,
    /// Eingeklappte Abschnitte der Galerie (Schlüssel aus `grid_layout::section_key`) und Zähler
    /// für das Layout; beim Wechsel der Quelle wieder alle offen
    folded: HashSet<String>,
    folded_gen: u64,
    /// Zählt jede Änderung von `view` (Schlüssel des Layout-Caches)
    view_gen: u64,
    /// Nach einer Aktualisierung (z. B. im Hintergrund) dieses Foto an derselben Bildschirmstelle
    /// halten: (Position in `view`, Abstand der Kachel zur Oberkante der Galerie)
    grid_anchor: Option<(usize, f32)>,
    /// Auswahlrahmen beim Ziehen in der Galerie
    marquee: Option<Marquee>,
    /// Scrollen beim Ziehen am Rand (für den nächsten Frame)
    grid_autoscroll: f32,
    scroll_to_cur: bool,
    last_nav: Instant,
    status: Option<(String, bool, Instant)>,
    scans: Vec<Scan>,
    /// Nach Abschluss des Scans zu öffnender Ordner (Startparameter, noch nicht in der Library)
    pending_open: Option<PathBuf>,
    /// Beim Start gewünschte Datei (`--select`), wird nach dem Laden ausgewählt
    pending_select: Option<PathBuf>,
    /// Dialog „Ereignis zum Ordner“
    event_dialog: Option<EventDialog>,
    /// Dialog „EXIF-Daten ändern“
    exif_dialog: Option<exif_dialog::ExifDialog>,
    /// Dialoge „Neuer Unterordner“ / „Ordner löschen“
    folder_dialog: Option<folder_ops::FolderDialog>,
    /// Ordner wird im Ordnerbaum gezogen (verschieben)
    folder_drag: Option<folder_ops::FolderDrag>,
    /// Rückfrage „Gesichtserkennung ausschalten?“, laufendes Entfernen aus Sidecars und
    /// zwischengespeicherte Ordner ohne Gesichtserkennung
    face_off: Option<face_folders::FaceOff>,
    face_strip: Option<face_folders::FaceStrip>,
    face_excluded: Option<Vec<PathBuf>>,
    remove_dialog: Option<remove_folder::RemoveDialog>,
    /// Library-Statistik (Menü „Ansicht“)
    stats: Option<stats::StatsDialog>,
    broken: Option<broken::BrokenDialog>,
    /// Fuji-Looks: Sammlung und Dialog „Look benennen“
    looks: looks::LooksUi,
    /// Fenster „Backups“ (Jobs von fotoSync) und „Zu Backup hinzufügen“
    backup: backup::BackupUi,
    /// Einstellungsfenster (⚙) mit Tabs
    settings_win: settings_win::SettingsWin,
    /// „Vorgemerkte jetzt löschen“: Bestätigung, laufender Auftrag, Fehlerbericht
    purge_dialog: Option<delete_marked::PurgeDialog>,
    /// Maske „Ordner umsortieren“
    resort: Option<resort::ResortDialog>,
    resort_shots: Option<resort::ResortShots>,
    /// Reiter „Duplikate“
    dups: dups::DupsView,
    /// Rückfrage „Ganzen Ordner zum Löschen vormerken“
    mark_folder: Option<mark_folder::MarkFolderDialog>,
    /// Laufende „Bildqualität neu berechnen“-Aufträge und ihre Rückfrage
    recomputes: Vec<recompute::Recompute>,
    recompute_ask: Option<recompute::RecomputeAsk>,
    /// Dialog „Album exportieren“
    export: Option<export::ExportDialog>,
    /// Bearbeiten mehrerer Fotos aus der Galerie (Rückfrage, Fortschritt, Ergebnis)
    batch_edit: Option<batch_edit::BatchEdit>,
    /// Fenster „Bild reparieren“
    repair: Option<fotoedit::RepairWindow>,
    /// Auswahl wird gerade auf einen Ordner gezogen
    photo_drag: Option<move_drag::PhotoDrag>,
    /// Ordnerzeile unter dem Mauszeiger beim Ziehen (pro Frame neu)
    drop_folder: Option<PathBuf>,
    move_dialog: Option<move_drag::MoveDialog>,
    move_shot: Option<move_drag::MoveShot>,
    purge_job: Option<delete_marked::PurgeJob>,
    purge_report: Option<delete_marked::PurgeReport>,
    /// Suche/Filter (ohne Bewertung – die steht in `filter`)
    query: fotocore::album::Query,
    /// Filterleiste sichtbar
    filter_bar: bool,
    /// Zeitstrahl unter der Suchleiste (Datumsfilter) offen, mit Aufnahmen je Monat
    timeline_open: bool,
    /// Zeitstrahl der Suche: lückenlose Monats- und Wochenreihe (im Hintergrund gezählt)
    timeline_months: Option<stats::Load<(Vec<(String, i64)>, Vec<(String, i64)>)>>,
    /// Dialog „Filter: Blende …“ (Bedingung auf Aufnahmedaten/Bildqualität)
    field_edit: Option<filters::FieldEdit>,
    /// Filter geändert, wird nach kurzer Pause angewendet
    query_dirty: Option<Instant>,
    /// Suchfeld: getippter Text; in die Suche (`query.text`) kommt er erst mit Enter oder ab
    /// drei Zeichen nach einer Tipp-Pause (`search_due`), siehe `ui_filter_bar`
    search_input: String,
    /// Zuletzt aus dem Suchfeld übernommener Text – weicht `query.text` davon ab, wurde die Suche
    /// von außen gesetzt (Sprung, Album, MCP) und das Feld übernimmt sie
    search_applied: String,
    search_due: Option<Instant>,
    /// Ein Suchtext ist fertig übersetzt (Freitextsuche, `fotocore::semantic`): Suche neu laden
    semantic_ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    albums: Vec<fotocore::album::Album>,
    /// Anzahl Aufnahmen dynamischer Alben
    album_counts: HashMap<i64, i64>,
    /// Vorschläge für die Filterleiste
    all_keywords: Vec<(String, i64)>,
    /// Personen mit Zahl ihrer Fotos, häufigste zuerst (Auswahl „+ Person“)
    all_persons: Vec<(String, i64)>,
    cameras: Vec<String>,
    lenses: Vec<String>,
    /// Stichwörter für das Auswahlmenü der Filterleiste (ohne NSFW-Markierung, wenn ausgeblendet)
    filter_keywords: Vec<(String, i64)>,
    picker_text: String,
    /// Markierter Eintrag im offenen Auswahlmenü (↑/↓, Enter)
    picker_sel: usize,
    /// Auswahlmenü mit dieser Kennung im nächsten Frame öffnen (Screenshot-Hook)
    picker_open: Option<String>,
    album_dialog: Option<AlbumDialog>,
    /// Vorschläge für Ordner im Pfad, Ereignis, Laufwerk (Filter)
    path_hints: PathHints,
    /// Stichwörter/Bewertungen der ganzen Library aus den Sidecars einlesen
    indexer: Option<Indexer>,
    /// Anfragen des MCP-Servers an die Oberfläche
    mcp: Option<fotomcp::UiBridge<mcp::UiReq>>,
    help: fotocore::help_window::HelpWindow,
    /// Einführung beim ersten Start (ohne Library-Ordner) bzw. Begrüßung (siehe `ui/intro.rs`)
    intro: Option<fotocore::intro::Intro>,
    logo: Option<TextureHandle>,
    /// Bildschirmfotos der Ansichten (Umgebungsvariable `FOTORATING_SHOTS=<ordner>`, für Doku/Prüfung)
    shots: Option<Shots>,
    /// Fenster „Personen“ (Gesichtserkennung)
    faces: crate::faces::FacesUi,
    /// KI-Bewertung im Hintergrund (Ein/Aus und Fortschritt)
    ai: std::sync::Arc<fotofaces::quality::Shared>,
    /// Wünsche aus dem Tab „Personen“ (im nächsten Frame ausgeführt)
    face_actions: Vec<crate::faces::Action>,
    /// Reiter „Aktivität“ und Rückgängig
    activity: activity::ActivityUi,
    /// Gesichter je Aufnahme (Ordner, Stamm) für das Einzelbild
    face_cache: HashMap<(PathBuf, String), Vec<LoupeFace>>,
    /// Videowiedergabe in der Einzelansicht (gemeinsam mit fotoViewer, siehe `ui/video.rs`)
    video: fotovideo::VideoPane,
    video_shots: Option<video::VideoShots>,
    /// Tastenkürzel des Vergleichs prüfen (`FOTORATING_COMPARE_SHOTS=<ordner>`)
    compare_shots: Option<compare_shots::CompareShots>,
    select_shots: Option<select_shots::SelectShots>,
    /// Qualitätsanzeige prüfen (`FOTORATING_QUALITY_SHOTS=<ordner>`)
    quality_shots: Option<quality_shots::QualityShots>,
    scroll_shots: Option<scroll_shots::ScrollShots>,
    /// Frame-Zeiten messen (`FOTORATING_FRAME_LOG`)
    frame_log: frame_log::FrameLog,
    /// Bildfläche des zuletzt gezeichneten Bildes
    last_img_rect: Rect,
    /// Zoom- und Bewertungsleiste offen halten (nur für Bildschirmfotos)
    force_overlays: bool,
    /// Bewertung wirkt nur auf diese Aufnahme (Leiste/Sterne auf einer Kachel oder einem
    /// Vergleichsbild) statt auf die Auswahl; nur während des Klicks gesetzt.
    rate_only: Option<usize>,
}

struct Shots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

impl App {
    fn new(ctx: egui::Context, start: Option<Source>, select: Option<PathBuf>) -> anyhow::Result<App> {
        crate::startup_mark("Fenster bereit");
        let lib = Library::open_default()?;
        crate::startup_mark("Library geöffnet");
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8) - 1;
        let settings = Settings::load();
        fotocore::nsfw::set_hidden(settings.hide_nsfw);
        // Neue Version? Beim Öffnen nachsehen (höchstens alle 10 min), das Fenster
        // „Update verfügbar“ zeigt das Ergebnis. Lokale Builds haben kein Repository.
        if std::env::var_os("FOTORATING_UPDATE_SHOT").is_none() {
            fotocore::update::check_in_background_if_stale(600);
        }
        let last_person = settings.last_person;
        let sure_threshold = settings.sure_threshold;
        let person_order = settings.person_order;
        let mut app = App {
            loader: Loader::new(ctx.clone(), threads.max(2)),
            writer: Writer::new(ctx.clone()),
            lib,
            settings,
            imports: Vec::new(),
            folders: Vec::new(),
            roots: Vec::new(),
            hidden: Default::default(),
            nsfw_paths: HashSet::new(),
            kw_info: Default::default(),
            kw_menu: Default::default(),
            folder_filter: String::new(),
            folder_tree: Vec::new(),
            stamp: (0, 0, 0),
            last_poll: Instant::now(),
            was_focused: true,
            label_sync: None,
            source: None,
            title: String::new(),
            groups: Vec::new(),
            view: Vec::new(),
            cur: 0,
            selected: HashSet::new(),
            anchor: None,
            filter: Filter::All,
            mode: Mode::Grid,
            last_mode: Mode::Grid,
            loupe_skip: HashSet::new(),
            raw_mode: false,
            loupe_view: View::default(),
            cmp_items: Vec::new(),
            cmp_views: Vec::new(),
            cmp_active: 0,
            cmp_cols: 1,
            key_zoom: None,
            loupe_from_persons: false,
            open_shots: open_shots::OpenShots::from_env(),
            strip: filmstrip::Strip::default(),
            cmp_return: Mode::Grid,
            cmp_zoom: None,
            linked: true,
            tex: TexCache::default(),
            infos: HashMap::new(),
            editor: fotoedit::Editor::new(),
            edit_path: None,
            edit_ask: None,
            edit_quit: false,
            shooting: HashMap::new(),
            face_scan: HashMap::new(),
            face_scan_rx: None,
            unnamed: HashMap::new(),
            face_scan_dirty: true,
            face_scan_at: None,
            wanted: HashMap::new(),
            group_index: Default::default(),
            series_index: Default::default(),
            grid_cols: 1,
            grid_layout: Default::default(),
            grid_scroll: (0.0, 0.0),
            grid_cache: Default::default(),
            subfolder_view: false,
            folded: HashSet::new(),
            folded_gen: 0,
            view_gen: 0,
            grid_anchor: None,
            marquee: None,
            grid_autoscroll: 0.0,
            scroll_to_cur: false,
            last_nav: Instant::now(),
            status: None,
            scans: Vec::new(),
            pending_open: None,
            pending_select: select,
            event_dialog: None,
            exif_dialog: None,
            folder_dialog: None,
            folder_drag: None,
            face_off: None,
            face_strip: None,
            face_excluded: None,
            remove_dialog: None,
            stats: None,
            broken: None,
            looks: Default::default(),
            backup: backup::BackupUi::new(),
            settings_win: settings_win::SettingsWin::new(),
            purge_dialog: None,
            resort: None,
            resort_shots: resort::ResortShots::from_env(),
            dups: dups::DupsView::new(),
            mark_folder: None,
            recomputes: Vec::new(),
            recompute_ask: None,
            export: None,
            batch_edit: None,
            repair: None,
            photo_drag: None,
            drop_folder: None,
            move_dialog: None,
            move_shot: None,
            purge_job: None,
            purge_report: None,
            query: Default::default(),
            filter_bar: false,
            timeline_open: false,
            timeline_months: None,
            field_edit: None,
            query_dirty: None,
            search_input: String::new(),
            search_applied: String::new(),
            search_due: None,
            semantic_ready: Default::default(),
            albums: Vec::new(),
            album_counts: HashMap::new(),
            all_keywords: Vec::new(),
            all_persons: Vec::new(),
            cameras: Vec::new(),
            lenses: Vec::new(),
            filter_keywords: Vec::new(),
            picker_text: String::new(),
            picker_sel: 0,
            picker_open: None,
            album_dialog: None,
            path_hints: PathHints::default(),
            indexer: None,
            mcp: None,
            help: fotocore::help_window::HelpWindow::new(fotocore::help::Page::Rating),
            intro: None,
            logo: None,
            shots: std::env::var_os("FOTORATING_SHOTS").map(|d| Shots { dir: PathBuf::from(d), step: 0, at: Instant::now(), taken: false }),
            ai: Default::default(),
            faces: {
                let mut f = crate::faces::FacesUi::new();
                f.preselect_person(last_person);
                f.sure_threshold = sure_threshold;
                f.person_order = person_order;
                f
            },
            face_actions: Vec::new(),
            activity: Default::default(),
            face_cache: HashMap::new(),
            last_img_rect: Rect::NOTHING,
            force_overlays: false,
            rate_only: None,
            video: video::new_pane(&Settings::load()),
            video_shots: video::VideoShots::from_env(),
            compare_shots: compare_shots::CompareShots::from_env(),
            select_shots: select_shots::SelectShots::from_env(),
            quality_shots: quality_shots::QualityShots::from_env(),
            scroll_shots: scroll_shots::ScrollShots::from_env(),
            frame_log: frame_log::FrameLog::from_env(),
        };
        app.reload_sources();
        crate::startup_mark("Quellen geladen");
        app.reload_albums();
        crate::startup_mark("Alben geladen");
        // Vorschauen ausgeblendeter Aufnahmen aus dem gemeinsamen Cache nehmen (z. B. ältere Stände)
        relocate_private_previews();
        // KI-Bewertung im Hintergrund – nicht bei Bildschirmfoto-Läufen (außer FOTORATING_AI=1),
        // damit dort kein Modell geladen wird
        app.ai.enabled.store(app.settings.ai_quality, std::sync::atomic::Ordering::Relaxed);
        let shot_run = std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("FOTORATING_") && k.to_string_lossy().contains("SHOT"));
        if !shot_run || std::env::var_os("FOTORATING_AI").is_some() || std::env::var_os("FOTORATING_AI_SHOTS").is_some() {
            fotofaces::quality::spawn_background(app.ai.clone(), || fotocore::backup_state::read_live().is_some_and(|l| l.running));
        }
        // Freitextsuche über den Bildinhalt (Suchfeld): Textmodell anmelden, geladen wird es erst
        // beim ersten Suchtext; an- und aus mit der KI-Bewertung
        fotocore::semantic::set_enabled(app.settings.ai_quality);
        if !shot_run || std::env::var_os("FOTORATING_AI").is_some() {
            fotofaces::text::register();
            let ready = app.semantic_ready.clone();
            let c = ctx.clone();
            fotocore::semantic::set_notify(move || {
                ready.store(true, std::sync::atomic::Ordering::Relaxed);
                c.request_repaint();
            });
        }
        // Kopfdrehung für ältere Gesichter einmalig nachtragen (endet, wenn alles erledigt
        // ist) – nicht bei Bildschirmfoto-Läufen, außer FOTORATING_LANDMARKS=1
        if !shot_run || std::env::var_os("FOTORATING_LANDMARKS").is_some() {
            fotofaces::landmarks::spawn_background(|| fotocore::backup_state::read_live().is_some_and(|l| l.running));
        }
        // Bildqualität und Serien der ganzen Library messen (wie fotoSync; nie beide zugleich, ruht
        // während eines Backups) – nicht bei Bildschirmfoto-Läufen, außer FOTORATING_QUALITY=1 und
        // FOTORATING_AI_SHOTS (prüft „Bildqualität neu berechnen“)
        if std::env::var_os("FOTORATING_QUALITY").is_some() || std::env::var_os("FOTORATING_AI_SHOTS").is_some() || !std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("FOTORATING_") && k.to_string_lossy().contains("SHOT")) {
            fotocore::quality::spawn_background(|| fotocore::backup_state::read_live().is_some_and(|l| l.running), false);
        }
        // Prüfsummen für den Reiter „Duplikate“ vorberechnen (wie fotoSync; nie beide zugleich)
        if std::env::var_os("FOTORATING_DUPS_SHOTS").is_none() {
            fotocore::os::spawn_dup_hashing(|| false);
            // Ereignis-Stichwörter für den Bestand – nur, solange fotoSync nicht läuft (das hält
            // dann die Sperre und weiß, wann es synchronisiert)
            fotocore::event_keywords::spawn_background(|| fotocore::backup_state::read_live().is_some_and(|l| l.running), false);
            // Fuji-Looks als Stichwort, falls eingeschaltet (ebenso)
            fotocore::look_keywords::spawn_background(|| fotocore::backup_state::read_live().is_some_and(|l| l.running), false);
            // Aufnahmedaten für Filter nachtragen (ebenso nur ohne laufendes fotoSync)
            fotocore::exif_values::spawn_background(|| fotocore::backup_state::read_live().is_some_and(|l| l.running), false);
        }
        // Ausgeblendete Ordner/Alben still übergehen, als gäbe es sie nicht
        if start.as_ref().is_some_and(|s| app.source_hidden(s)) {
            app.pending_select = None;
        }
        let start = start
            .filter(|s| !app.source_hidden(s))
            .or_else(|| app.settings.last_folder.clone().map(|f| Source::Folder(PathBuf::from(f))).filter(|s| !app.source_hidden(s)))
            .or_else(|| app.settings.last_import.map(Source::Import))
            .or_else(|| app.imports.first().map(|i| Source::Import(i.id)));
        if let Some(s) = start {
            app.open(s.clone());
            if let (Source::Folder(dir), true) = (&s, app.groups.is_empty()) {
                // Ordner noch nicht in der Library: einlesen und danach öffnen
                if dir.is_dir() {
                    app.start_scan(dir.clone());
                    app.pending_open = Some(dir.clone());
                }
            }
        }
        crate::startup_mark("Startquelle geöffnet");
        // Library-Ordner im Hintergrund auf neue Dateien prüfen
        for r in app.roots.clone() {
            app.start_scan(r);
        }
        app.start_indexer();
        app.intro = intro::first(&app.roots);
        // MCP-Server für KI-Assistenten (nur 127.0.0.1); nicht bei Bildschirmfoto-Läufen
        if std::env::var_os("FOTORATING_SHOTS").is_none() && std::env::var_os("FOTORATING_NO_MCP").is_none() {
            app.mcp = Some(mcp::start(ctx.clone()));
        }
        Ok(app)
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error, Instant::now()));
    }

    // -----------------------------------------------------------------------
    // Ausgeblendete Ordner, Alben und Personen (siehe `fotocore::hidden`)
    // -----------------------------------------------------------------------

    /// Ist die Quelle ausgeblendet?
    fn source_hidden(&self, s: &Source) -> bool {
        if fotocore::hidden::revealed() {
            return false;
        }
        match s {
            Source::Folder(p) => self.hidden.folder_hidden(p),
            Source::Album(id) => fotocore::album::get(&self.lib.conn, *id).ok().flatten().is_none_or(|a| a.hidden),
            Source::Person(id) => fotocore::faces::persons(&self.lib).map(|ps| !ps.iter().any(|p| p.id == *id)).unwrap_or(true),
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // Daten
    // -----------------------------------------------------------------------

    fn current(&self) -> Option<&Group> {
        self.view.get(self.cur).and_then(|&i| self.groups.get(i))
    }

    fn current_idx(&self) -> Option<usize> {
        self.view.get(self.cur).copied()
    }

    fn display_path(&self, gi: usize) -> Option<PathBuf> {
        self.groups.get(gi).and_then(|g| g.display(self.raw_mode)).map(Path::to_path_buf)
    }
}

fn short_err(e: &str) -> String {
    let s: String = e.chars().take(60).collect();
    if s.contains("Format") { s } else { tr!("Fehler: {s}", s) }
}

fn fit_rect(area: Rect, size: Vec2) -> Rect {
    let s = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * s)
}

/// Bewertung groß oben links im Einzelbild, auf einer halbtransparenten Pille (wird zurückgegeben).
fn overlay_labels(ui: &egui::Ui, rect: Rect, g: &Group, tag: Option<&str>) -> Rect {
    let l = &g.labels;
    let painter = ui.painter_at(rect);
    let mut items: Vec<(String, Color32, f32)> = vec![(st::stars(l.rating), if l.rating > 0 { GOLD } else { st::FAINT }, font::OVERLAY)];
    match l.pick {
        Pick::Accepted => items.push(("✔ Pick".into(), PICK_GREEN, font::HEADING)),
        Pick::Rejected => items.push(("✖ Reject".into(), REJECT_RED, font::HEADING)),
        _ => {}
    }
    if l.to_delete {
        items.push((tr!("🗑 zu löschen").into(), DELETE_PURPLE, font::HEADING));
    }
    if g.nsfw() {
        items.push(("NSFW".into(), marks::NSFW_COLOR, font::HEADING));
    }
    if let Some(tag) = tag {
        items.push((tag.into(), st::INFO, font::HEADING));
    }
    let galleys: Vec<_> = items.into_iter().map(|(t, c, s)| painter.layout_no_wrap(t, st::semibold(s), c)).collect();
    let gap = 14.0;
    // Farbpunkt am Ende der Pille
    let dot_d = if g.color != ColorLabel::None { 16.0 } else { 0.0 };
    let w: f32 = galleys.iter().map(|g| g.size().x).sum::<f32>() + gap * (galleys.len() as f32 - 1.0) + if dot_d > 0.0 { gap + dot_d } else { 0.0 };
    let h = galleys.iter().map(|g| g.size().y).fold(0.0, f32::max);
    let bg = Rect::from_min_size(rect.min + Vec2::new(space::M, space::M), Vec2::new(w + 2.0 * space::M, h + space::S));
    painter.rect_filled(bg, radius::PILL, st::label_bg());
    let mut x = bg.left() + space::M;
    for g in galleys {
        let gy = bg.center().y - g.size().y / 2.0;
        let gw = g.size().x;
        painter.galley(Pos2::new(x, gy), g, st::TEXT);
        x += gw + gap;
    }
    if dot_d > 0.0 {
        marks::dot(&painter, Pos2::new(x + dot_d / 2.0, bg.center().y), dot_d / 2.0, g.color);
    }
    bg
}

/// Verschiebt im Hintergrund Vorschauen/Gesichtsausschnitte ausgeblendeter Aufnahmen aus dem
/// gemeinsamen Cache in deren versteckten Ordner beim Foto (siehe `fotocore::preview`).
pub(crate) fn relocate_private_previews() {
    fotocore::preview::private_changed();
    let _ = std::thread::Builder::new().name("private-previews".into()).spawn(|| {
        match Library::open_default().and_then(|lib| fotocore::preview::relocate_private(&lib)) {
            Ok(_) => {}
            Err(e) => log::warn!("Vorschauen ausgeblendeter Aufnahmen: {e:#}"),
        }
    });
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.backup_shot_input(raw);
        self.scroll_shot_input(raw);
        self.stats_shot_input(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        let ctx = ui.ctx().clone();
        // Sprache in einem anderen Programm umgestellt? (alle 2 s geprüft)
        if fotocore::i18n::poll() {
            ctx.request_repaint();
        }
        self.frame_log.begin(frame.info().cpu_usage);
        self.frame_log.log_renderer(frame);
        self.tex.frame += 1;
        if self.tex.frame == 1 {
            crate::startup_mark("erstes Bild");
        }
        self.poll(&ctx);
        self.poll_looks();
        self.frame_log.mark("poll");
        self.pump_mcp();
        self.track_loupe_session();
        self.run_select_shots(&ctx);
        self.handle_keys(&ctx);
        self.edit_guard(&ctx);
        self.sync_compare_cur();
        self.ui_faces(&ctx);
        self.frame_log.mark("tasten");

        let bar = |m: Margin| egui::Frame::new().fill(st::PANEL).inner_margin(m);
        fotocore::ui_kit::test_mode_banner(ui);
        egui::Panel::top("top")
            .exact_size(size::TOOLBAR)
            .frame(bar(Margin::symmetric(space::M as i8, 0)))
            .show(ui, |ui| self.ui_top(ui));
        if self.filter_bar && !self.mode.is_tab() {
            egui::Panel::top("filterbar")
                .frame(bar(Margin::symmetric(space::M as i8, space::XS as i8)))
                .show(ui, |ui| self.ui_filter_bar(ui));
        }
        if self.mode == Mode::Loupe && self.editing_here() {
            egui::Panel::top("editbar")
                .frame(bar(Margin::symmetric(space::M as i8, space::XS as i8)))
                .show(ui, |ui| self.ui_edit_bar(ui));
        }
        egui::Panel::bottom("status")
            .exact_size(size::STATUSBAR)
            .frame(bar(Margin::symmetric(space::M as i8, 0)))
            .show(ui, |ui| self.ui_status(ui));
        if self.settings.show_sources && !self.mode.is_tab() {
            egui::Panel::left("sources")
                .default_size(size::SIDEBAR)
                .size_range(160.0..=800.0)
                .frame(bar(Margin { left: space::S as i8, right: space::S as i8, top: 0, bottom: 0 }))
                .show(ui, |ui| self.ui_sources(ui));
        }
        if self.settings.show_info && !self.mode.is_tab() {
            egui::Panel::right("info")
                .default_size(270.0)
                .size_range(200.0..=800.0)
                .frame(bar(Margin::symmetric(space::M as i8, space::M as i8)))
                .show(ui, |ui| self.ui_info(ui));
        }
        if self.settings.show_filmstrip && matches!(self.mode, Mode::Loupe | Mode::Compare) {
            // Nach den Seitenleisten: liegt nur unter dem Bild, nicht unter Quellen/Info
            egui::Panel::bottom("filmstrip")
                .resizable(true)
                .default_size(size::FILMSTRIP)
                .size_range(48.0..=260.0)
                .frame(bar(Margin::symmetric(space::S as i8, space::XS as i8)))
                .show(ui, |ui| self.ui_filmstrip(ui));
        }
        self.frame_log.mark("leisten");
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(st::CANVAS).inner_margin(Margin::same(space::XS as i8))).show(ui, |ui| match self.mode {
            Mode::Grid => self.ui_grid(ui),
            Mode::Loupe => self.ui_loupe(ui),
            Mode::Compare => self.ui_compare(ui),
            Mode::Persons => {
                let a = self.faces.ui_tab(ui);
                self.face_actions.extend(a);
            }
            Mode::Duplicates => self.ui_dups(ui),
            Mode::Activity => self.ui_activity(ui),
        });
        self.frame_log.mark("mitte");
        self.ui_help(&ctx);
        self.ui_intro(&ctx);
        self.ui_intro_shots(&ctx);
        self.ui_event_dialog(&ctx);
        self.ui_edit_ask(&ctx);
        self.ui_batch_edit(&ctx);
        self.ui_repair(&ctx);
        self.run_edit_shots(&ctx);
        self.ui_exif_dialog(&ctx);
        self.ui_folder_dialog(&ctx);
        self.ui_face_off(&ctx);
        self.ui_remove_dialog(&ctx);
        fotocore::ui_kit::update_dialog(&ctx);
        self.ui_update_shot(&ctx);
        self.ui_stats(&ctx);
        self.ui_broken(&ctx);
        self.ui_look_dialog(&ctx);
        self.ui_purge(&ctx);
        self.ui_mark_folder(&ctx);
        self.poll_recompute(&ctx);
        self.ui_recompute_ask(&ctx);
        // vor dem Fotos-Ziehen: beide teilen sich das Ablageziel `drop_folder`
        self.update_folder_drag(&ctx);
        self.update_photo_drag(&ctx);
        self.ui_move_dialog(&ctx);
        self.ui_album_dialog(&ctx);
        self.ui_export(&ctx);
        self.ui_field_dialog(&ctx);
        self.ui_settings(&ctx);
        self.ui_backup(&ctx);
        self.ui_resort(&ctx);
        self.poll_dups(&ctx);
        self.poll_activity(&ctx);
        self.run_activity_shot(&ctx);
        self.run_shots(&ctx);
        self.run_video_shots(&ctx);
        self.run_compare_shots(&ctx);
        self.run_quality_shots(&ctx);
        self.run_ai_shots(&ctx);
        self.run_open_shots(&ctx);
        self.sync_video(&ctx);
        self.frame_log.mark("dialoge");
        self.plan_background();
        self.frame_log.mark("planen");
        self.submit_jobs();
        self.frame_log.mark("auftraege");
        self.frame_log.end();
        self.run_scroll_shots(&ctx);
        if !self.scans.is_empty() || self.indexer.is_some() || self.query_dirty.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else {
            ctx.request_repaint_after(Duration::from_secs(3));
        }
    }
}
