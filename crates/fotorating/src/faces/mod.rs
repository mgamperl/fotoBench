//! Tab „Personen“ im Hauptfenster von fotoRating: Gesichter suchen (ganze Library
//! oder ein Ordner), Personen verwalten, Vorschläge übernehmen/ablehnen und unbekannte
//! Gesichter – nach Ähnlichkeit sortiert – markieren und Personen zuordnen. Änderungen landen sofort in der Library und – im
//! Hintergrund – als MWG-Regionen und Stichwörter in den XMP-Sidecars.
//!
//! Anbindung an fotoLib (bewusst schmal): [`FacesUi::tick`] jeden Frame, [`FacesUi::ui_tab`]
//! zeichnet den Tab und liefert [`Action`]s
//! („Foto öffnen“, „Fotos einer Person zeigen“), [`FacesUi::scan_folder`] startet die Suche
//! für einen Ordner (Kontextmenü im Ordnerbaum).
//!
//! [`FacesUi::face_menu`] ist das Menü eines Gesichts in der Einzelbildansicht.
//!
//! `FOTORATING_FACES_SHOTS=<ordner>`: öffnet den Tab, nimmt alle Reiter auf (bei „Unbekannte“
//! mit Fotovorschau der Auswahl, danach das Menü „Was zählt als Gesicht“, die ausgeblendeten
//! Gesichter und das Fenster „Andere Person“ bei den Vorschlägen; bei „Personen“ die offene
//! Liste von „Zusammenführen“) und beendet
//! das Programm (für Doku/Prüfung).

mod thumbs;
mod worker;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, Vec2};
use fotocore::activity;
use fotocore::faces::{self, Face, Person, PersonExamples, PersonFolder, Scope};
use fotocore::library::Library;
use fotocore::theme::{font, radius, space};
use fotocore::{i18n, tk, tr, trn};
use fotofaces::scan::ScanJob;

use crate::style as st;
use thumbs::Thumbs;
use worker::{Done, Job, Worker};

/// Vorgabe und Auswahl für „Sichere übernehmen“.
pub const SURE_DEFAULT: f32 = 0.70;
const SURE_CHOICES: [f32; 5] = [0.60, 0.65, 0.70, 0.75, 0.80];

/// Gemessene Trefferquote je Schwelle (Library mit 6 700 bestätigten Gesichtern, 3 600
/// ignorierten und 1 800 Ablehnungen; Vorschlag inkl. Serienbonus, siehe
/// `crates/core/examples/face_eval.rs`).
fn sure_precision_text(t: f32) -> String {
    let (prec, one_in, cover) = match (t * 100.0).round() as i32 {
        ..=60 => (99.5, 200, 95),
        61..=65 => (99.7, 300, 91),
        66..=70 => (99.8, 400, 86),
        71..=75 => (99.7, 370, 77),
        _ => (99.8, 400, 66),
    };
    tr!(
        "Gemessen an deinen bestätigten Gesichtern: {prec} % (etwa 1 Fehler auf {one_in}) richtig; erkennt {cover} % der bekannten Gesichter.",
        prec = i18n::decimal(prec, 1),
        one_in,
        cover
    )
}

/// Gezogene Person bzw. gezogener Ordner in der Personenliste (Drag & Drop).
#[derive(Clone, Copy)]
struct DragPerson(i64);
#[derive(Clone, Copy)]
struct DragFolder(i64);

/// Änderung aus der Personenliste (nach dem Zeichnen ausgeführt).
enum ListOp {
    MovePerson { person: i64, folder: Option<i64>, before: Option<i64> },
    MoveFolder { folder: i64, before: Option<i64> },
    Toggle(Option<i64>),
    Rename(i64, String),
    Delete(i64),
    Select(i64),
}

/// Wünsche an das Hauptfenster.
pub enum Action {
    /// Datei auswählen und in der Lupe zeigen
    OpenPhoto(PathBuf),
    /// Alle Fotos einer Person als Quelle öffnen
    ShowPerson(i64),
    /// Galerie mit allen Fotos eines Monats (`JJJJ-MM`) öffnen
    ShowMonth(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Persons,
    Suggestions,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopeChoice {
    All,
    Current,
    Picked(PathBuf),
}

/// Ergebnis der Personenauswahl beim Zuordnen.
#[derive(Debug, Clone)]
enum Pick {
    Existing(i64),
    New(String),
}

const CELL: f32 = 112.0;
const SMALL_CELL: f32 = 84.0;

struct Shots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

pub struct FacesUi {
    /// Tab soll angezeigt werden (Suche gestartet, Bildschirmfotos) – siehe [`FacesUi::take_open`]
    pub open: bool,
    /// Gesichter/Personen geändert (für die Markierungen im Einzelbild)
    changed: bool,
    lib: Option<Library>,
    thumbs: Option<Thumbs>,
    worker: Option<Worker>,
    tab: Tab,

    scan: Option<ScanJob>,
    scope: ScopeChoice,
    recursive: bool,
    current_folder: Option<PathBuf>,
    /// Ordner-Scan, der beim nächsten Frame starten soll
    start_scope: Option<Scope>,

    persons: Vec<Person>,
    names: HashMap<i64, String>,
    /// Anzeigename: der Name, bei gleichnamigen Personen mit Ordner („Anna · Familie“)
    labels: HashMap<i64, String>,
    /// Ordnername je Person (Personen ohne Ordner fehlen)
    person_folder: HashMap<i64, String>,
    person_filter: String,
    show_ignored: bool,
    /// Personen-Ordner (Anzeigereihenfolge)
    folders: Vec<PersonFolder>,
    /// Zugeklappte Ordner (None = „Ohne Ordner“)
    collapsed: HashSet<Option<i64>>,
    /// Name für einen neuen Ordner (Some = Eingabefeld offen)
    new_folder: Option<String>,
    /// Ordner, der gerade umbenannt wird
    folder_edit: Option<(i64, String)>,
    sel_person: Option<i64>,
    /// Personendaten (Felder) für `sel_person` noch füllen, sobald die Personen geladen sind
    fill_pending: bool,
    /// Personenliste einmal zur gewählten Person scrollen
    scroll_to_person: bool,
    /// Schwelle für „Sichere übernehmen“ (0..1, in den Einstellungen gemerkt)
    pub sure_threshold: f32,
    person_faces: Vec<Face>,
    /// Aufnahmedatum je Gesicht (ISO, lokale Kamerazeit) für die Anzeige im Gitter
    person_dates: HashMap<i64, String>,
    /// Reihenfolge der Fotos einer Person (in den Einstellungen gemerkt)
    pub person_order: faces::PersonOrder,
    /// „Best of“: je Monat das beste Foto der Person als Zeitleiste statt aller Fotos
    best_of: bool,
    best: Vec<faces::BestOf>,
    rename: String,
    keywords: String,
    merge_into: Option<i64>,
    /// Suchtext im Feld „Zusammenführen“
    merge_text: String,
    confirm_delete: bool,

    sug_person: Option<i64>,
    suggestions: Vec<Face>,
    cursor: usize,
    selected: HashSet<i64>,
    grid_cols: usize,
    scroll_to_cursor: bool,
    /// Vorschläge: Fenster „Andere Person“ (Taste S) für diese Gesichter
    assign_popup: Option<Vec<i64>>,
    /// Lage der umrandeten Vorschlags-Kachel (für das Fenster „Andere Person“)
    cursor_rect: Option<Rect>,

    /// Unbekannte Gesichter, nach Ähnlichkeit sortiert
    unknown: Vec<Face>,
    unknown_stale: bool,
    unknown_loading: bool,
    /// Seit dem letzten „Vorschläge aktualisieren“ zugeordnete Gesichter
    named_since_refresh: usize,
    /// Anker für Umschalt+Klick (Index in der angezeigten Liste)
    anchor: Option<usize>,
    /// Beispiele je Person für die Namensvorschläge (Cache)
    examples: Option<Vec<PersonExamples>>,
    rank_cache: Option<(Vec<i64>, Vec<(i64, f32)>)>,
    /// Eingaben der Personenauswahl (Seitenleiste bzw. Kontextmenü)
    assign_text: String,
    menu_text: String,
    menu_focus: bool,

    dirty: bool,
    refresh_at: Option<Instant>,
    status: Option<(String, bool, Instant)>,
    /// Ergebnis des zuletzt beendeten Suchlaufs (für die Statusleiste des Hauptfensters)
    scan_done: Option<(String, bool)>,
    /// „Foto zeigen“ aus einem Kontextmenü
    pending_open: Option<PathBuf>,
    /// „Was als Gesicht zählt“: Entwurf im Menü, gespeicherter Stand, ausgeblendete Anzahl
    accept_edit: Option<faces::Accept>,
    accept_saved: Option<faces::Accept>,
    accept_hidden: Option<(faces::Accept, i64)>,
    /// Statt der unbekannten die Gesichter zeigen, die diese Grenzen ausblenden (zum Prüfen)
    accept_preview: Option<(faces::Accept, Vec<Face>)>,
    shots: Option<Shots>,
}

/// Tooltip für „Trotzdem zeigen“.
fn keep_hint() -> &'static str {
    tr!("Diese Gesichter zählen ab jetzt trotz Mindestgröße und -sicherheit: Sie erscheinen bei „Unbekannt“ und bekommen Vorschläge.")
}

/// Höchstzahl der ausgeblendeten Gesichter in der Prüfansicht.
const HIDDEN_PREVIEW_MAX: usize = 2000;

impl FacesUi {
    pub fn new() -> FacesUi {
        let shots = std::env::var_os("FOTORATING_FACES_SHOTS").map(|d| Shots { dir: PathBuf::from(d), step: 0, at: Instant::now(), taken: false });
        FacesUi {
            open: shots.is_some(),
            changed: false,
            lib: None,
            thumbs: None,
            worker: None,
            tab: Tab::Persons,
            scan: None,
            scope: ScopeChoice::All,
            recursive: true,
            current_folder: None,
            start_scope: None,
            persons: Vec::new(),
            names: HashMap::new(),
            labels: HashMap::new(),
            person_folder: HashMap::new(),
            person_filter: String::new(),
            show_ignored: false,
            folders: Vec::new(),
            collapsed: HashSet::new(),
            new_folder: None,
            folder_edit: None,
            sel_person: None,
            fill_pending: false,
            scroll_to_person: false,
            sure_threshold: SURE_DEFAULT,
            person_faces: Vec::new(),
            person_dates: HashMap::new(),
            person_order: faces::PersonOrder::default(),
            best_of: false,
            best: Vec::new(),
            rename: String::new(),
            keywords: String::new(),
            merge_into: None,
            merge_text: String::new(),
            confirm_delete: false,
            sug_person: None,
            suggestions: Vec::new(),
            cursor: 0,
            selected: HashSet::new(),
            grid_cols: 1,
            scroll_to_cursor: false,
            assign_popup: None,
            cursor_rect: None,
            unknown: Vec::new(),
            unknown_stale: true,
            unknown_loading: false,
            named_since_refresh: 0,
            anchor: None,
            examples: None,
            rank_cache: None,
            assign_text: String::new(),
            menu_text: String::new(),
            menu_focus: false,
            dirty: true,
            refresh_at: None,
            status: None,
            pending_open: None,
            accept_edit: None,
            accept_saved: None,
            accept_hidden: None,
            accept_preview: None,
            scan_done: None,
            shots,
        }
    }

    /// Gesichter im Ordner (mit Unterordnern) im Hintergrund suchen – der Tab
    /// „Personen“ wird dafür nicht geöffnet (Fortschritt in der Statusleiste).
    pub fn scan_folder(&mut self, folder: &Path) {
        self.scope = ScopeChoice::Picked(folder.to_path_buf());
        self.recursive = true;
        self.start_scope = Some(Scope::Folder { path: folder.to_path_buf(), recursive: true });
    }

    /// Fenster öffnen und Gesichter in der ganzen Library suchen.
    pub fn scan_all(&mut self) {
        self.open = true;
        self.scope = ScopeChoice::All;
        self.start_scope = Some(Scope::All);
    }

    /// Stand des laufenden bzw. letzten Suchlaufs (für MCP).
    pub fn scan_progress(&self) -> Option<fotofaces::scan::Progress> {
        self.scan.as_ref().map(|s| s.snapshot())
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error, Instant::now()));
    }

    /// Meldung eines gerade beendeten Suchlaufs (einmalig).
    pub fn take_scan_done(&mut self) -> Option<(String, bool)> {
        self.scan_done.take()
    }

    fn lib(&mut self) -> Option<&Library> {
        if self.lib.is_none() {
            match Library::open_default() {
                Ok(l) => self.lib = Some(l),
                Err(e) => {
                    self.status = Some((format!("Library: {e:#}"), true, Instant::now()));
                    return None;
                }
            }
        }
        self.lib.as_ref()
    }

    // -----------------------------------------------------------------------
    // Daten
    // -----------------------------------------------------------------------

    fn reload(&mut self) {
        self.dirty = false;
        let Some(lib) = self.lib() else { return };
        let res = (|| -> anyhow::Result<_> {
            let persons = faces::persons(lib)?;
            Ok(persons)
        })();
        match res {
            Ok(p) => {
                self.names = p.iter().map(|p| (p.id, p.name.clone())).collect();
                self.persons = p;
            }
            Err(e) => self.set_status(tr!("Personen laden fehlgeschlagen: {e}", e = format!("{e:#}")), true),
        }
        self.reload_folders();
        if self.sel_person.is_some_and(|id| !self.names.contains_key(&id)) {
            self.sel_person = None;
        }
        if self.sel_person.is_none() {
            self.sel_person = self.persons.iter().find(|p| !p.ignored).map(|p| p.id);
            self.fill_person_fields();
        } else if std::mem::take(&mut self.fill_pending) {
            self.fill_person_fields();
        }
        if self.sug_person.is_some_and(|id| !self.names.contains_key(&id)) {
            self.sug_person = None;
        }
        self.reload_person_faces();
        self.reload_suggestions();
        self.unknown_stale = true;
        self.examples = None;
        self.rank_cache = None;
    }

    fn reload_persons_only(&mut self) {
        let Some(lib) = self.lib() else { return };
        if let Ok(p) = faces::persons(lib) {
            self.names = p.iter().map(|p| (p.id, p.name.clone())).collect();
            self.persons = p;
        }
        self.reload_folders();
    }

    fn reload_folders(&mut self) {
        let Some(lib) = self.lib() else { return };
        if let Ok(f) = faces::person_folders(lib) {
            self.folders = f;
        }
        self.update_labels();
    }

    /// Ordner je Person und Anzeigenamen neu bilden (nach dem Laden von Personen/Ordnern).
    fn update_labels(&mut self) {
        let fname: HashMap<i64, &str> = self.folders.iter().map(|f| (f.id, f.name.as_str())).collect();
        self.person_folder = self.persons.iter().filter_map(|p| p.folder.and_then(|f| fname.get(&f)).map(|n| (p.id, n.to_string()))).collect();
        let mut count: HashMap<String, usize> = HashMap::new();
        for p in &self.persons {
            *count.entry(p.name.to_lowercase()).or_default() += 1;
        }
        self.labels = self
            .persons
            .iter()
            .map(|p| {
                let dup = count.get(&p.name.to_lowercase()).is_some_and(|&c| c > 1);
                let label = match self.person_folder.get(&p.id) {
                    Some(f) if dup => format!("{} · {f}", p.name),
                    _ => p.name.clone(),
                };
                (p.id, label)
            })
            .collect();
    }

    /// Feld „Zusammenführen“: tippen filtert die übrigen Personen (alphabetisch, mit Ordner),
    /// ↑/↓ wählt, Enter oder Klick übernimmt.
    fn merge_picker(&mut self, ui: &mut egui::Ui, current: i64) {
        let open_id = egui::Id::unique("merge-picker-open");
        let hl_id = egui::Id::unique("merge-picker-hl");
        // feste Breite: das Feld bestimmt in der Tabelle die Spaltenbreite (auch für Name/Stichwörter)
        let r = ui.add_sized([320.0, ui.spacing().interact_size.y], fotocore::ui_kit::text_field(&mut self.merge_text).hint_text(tr!("Person suchen …")));
        if r.changed() {
            // Text geändert: bisherige Wahl gilt nicht mehr
            self.merge_into = None;
            ui.data_mut(|d| d.insert_temp(hl_id, 0usize));
        }
        let mut open: bool = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
        if r.gained_focus() || r.changed() {
            open = true;
        }
        let low = self.merge_text.trim().to_lowercase();
        let mut list: Vec<(i64, String, Option<String>)> = self
            .persons
            .iter()
            .filter(|o| o.id != current && !o.ignored)
            .filter(|o| low.is_empty() || o.name.to_lowercase().contains(&low))
            .map(|o| (o.id, o.name.clone(), self.person_folder.get(&o.id).cloned()))
            .collect();
        list.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then_with(|| a.2.cmp(&b.2)));
        // Treffer am Wortanfang zuerst
        list.sort_by_key(|e| !e.1.to_lowercase().starts_with(&low));
        let mut hl: usize = ui.data(|d| d.get_temp(hl_id)).unwrap_or(0);
        hl = hl.min(list.len().saturating_sub(1));
        let mut pick: Option<usize> = None;
        if r.has_focus() {
            let (up, down) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown)));
            if up {
                hl = hl.saturating_sub(1);
            }
            if down {
                hl = (hl + 1).min(list.len().saturating_sub(1));
            }
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && open && !list.is_empty() {
            pick = Some(hl);
        }
        if open && !list.is_empty() {
            let area = egui::Area::new(egui::Id::unique("merge-picker-list")).order(egui::Order::Foreground).fixed_pos(r.rect.left_bottom() + Vec2::new(0.0, 2.0)).show(ui.ctx(), |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| {
                    ui.set_min_width(r.rect.width() - 12.0);
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for (i, (_, name, folder)) in list.iter().enumerate() {
                            let resp = ui.horizontal(|ui| {
                                let resp = ui.selectable_label(i == hl, name);
                                if let Some(f) = folder {
                                    ui.label(RichText::new(f).color(st::FAINT).size(font::CAPTION));
                                }
                                resp
                            });
                            if i == hl && (r.has_focus() && ui.input(|i| i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowUp))) {
                                resp.inner.scroll_to_me(None);
                            }
                            if resp.inner.clicked() {
                                pick = Some(i);
                            }
                        }
                    });
                });
            });
            // Klick außerhalb von Feld und Liste schließt; Esc ebenso
            let outside = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !r.rect.contains(p)));
            if outside || ui.input(|i| i.key_pressed(Key::Escape)) {
                open = false;
            }
        }
        if let Some(i) = pick
            && let Some((id, name, folder)) = list.get(i)
        {
            self.merge_into = Some(*id);
            self.merge_text = match folder {
                Some(f) if self.labels.get(id).is_some_and(|l| l != name) => format!("{name} · {f}"),
                _ => name.clone(),
            };
            open = false;
            hl = 0;
        }
        ui.data_mut(|d| {
            d.insert_temp(open_id, open);
            d.insert_temp(hl_id, hl);
        });
    }

    /// Anzeigename einer Person (siehe `labels`).
    fn label(&self, id: i64) -> Option<String> {
        self.labels.get(&id).or_else(|| self.names.get(&id)).cloned()
    }

    /// Ordner-Aktion ausführen und Liste neu laden (Fehler in die Statuszeile).
    fn folder_op(&mut self, what: &str, op: impl FnOnce(&Library) -> anyhow::Result<()>) {
        let Some(lib) = self.lib() else { return };
        if let Err(e) = op(lib) {
            self.set_status(format!("{}: {e:#}", i18n::t(what)), true);
        }
        self.reload_persons_only();
    }

    fn reload_person_faces(&mut self) {
        let (sel, order, best_of) = (self.sel_person, self.person_order, self.best_of);
        let Some(lib) = self.lib() else { return };
        let v = match sel {
            Some(id) => faces::faces_of_person(lib, id, order).unwrap_or_default(),
            None => Vec::new(),
        };
        let best = match (sel, best_of) {
            (Some(id), true) => faces::best_per_month(lib, id).unwrap_or_else(|e| {
                log::warn!("Best of laden: {e:#}");
                Vec::new()
            }),
            _ => Vec::new(),
        };
        self.person_dates = v.iter().filter_map(|(f, d)| Some((f.id, d.clone()?))).collect();
        self.person_faces = v.into_iter().map(|(f, _)| f).collect();
        self.best = best;
    }

    fn reload_suggestions(&mut self) {
        let p = self.sug_person;
        let Some(lib) = self.lib() else { return };
        let v = faces::suggestions(lib, p).unwrap_or_default();
        self.suggestions = v;
        self.selected.clear();
        self.cursor = self.cursor.min(self.suggestions.len().saturating_sub(1));
    }

    /// Unbekannte Gesichter im Hintergrund sortiert laden, auf Wunsch nach neu berechneten Vorschlägen.
    fn request_unknown(&mut self, refresh: bool) {
        if let Some(w) = &mut self.worker {
            if refresh {
                w.send(Job::Refresh);
            }
            w.send(Job::Unknown);
            self.unknown_loading = true;
            self.unknown_stale = false;
        }
    }

    /// Person im Tab „Personen“ wählen (auch aus den Vorschlägen: „zuletzt gewählte Person“).
    fn select_person(&mut self, id: i64) {
        if self.sel_person == Some(id) {
            return;
        }
        self.sel_person = Some(id);
        self.fill_person_fields();
        self.reload_person_faces();
    }

    /// Personenbild (Gesichtsausschnitt) zu einem Namen, z. B. für die Personen-Auswahl der Suche.
    /// Lädt im Hintergrund nach; bis dahin `None`.
    pub fn person_cover(&mut self, name: &str) -> Option<TextureHandle> {
        if self.dirty {
            self.reload();
        }
        let cover = self.persons.iter().find(|p| p.name.eq_ignore_ascii_case(name))?.cover.clone()?;
        self.thumb(&cover)
    }

    /// Zuletzt gewählte Person (wird in den Einstellungen gemerkt).
    pub fn sel_person(&self) -> Option<i64> {
        self.sel_person
    }

    /// Beim Start: zuletzt gewählte Person vorwählen (fällt beim Laden auf die erste zurück,
    /// wenn es sie nicht mehr gibt oder sie gerade nicht sichtbar ist).
    pub fn preselect_person(&mut self, id: Option<i64>) {
        if id.is_some() {
            self.sel_person = id;
            self.fill_pending = true;
            self.scroll_to_person = true;
        }
    }

    fn fill_person_fields(&mut self) {
        let p = self.sel_person.and_then(|id| self.persons.iter().find(|p| p.id == id));
        self.rename = p.map(|p| p.name.clone()).unwrap_or_default();
        self.keywords = p.map(|p| p.keywords.join(", ")).unwrap_or_default();
        self.merge_into = None;
        self.merge_text.clear();
        self.confirm_delete = false;
    }

    fn write(&mut self, groups: Vec<(PathBuf, String)>, remove: Vec<String>) {
        self.changed = true;
        if groups.is_empty() {
            return;
        }
        if let Some(w) = &mut self.worker {
            w.send(Job::Write { groups, remove });
        }
    }

    /// Vorschläge in Kürze neu berechnen (mehrere schnelle Änderungen zusammenfassen).
    fn refresh_soon(&mut self) {
        self.refresh_at = Some(Instant::now() + Duration::from_millis(1500));
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(t) = &mut self.thumbs {
            t.poll(ctx);
        }
        let mut reload_lists = false;
        let mut applied = false;
        let mut unknown: Option<Vec<Face>> = None;
        if let Some(w) = &mut self.worker {
            let mut msgs = Vec::new();
            while let Ok(d) = w.rx.try_recv() {
                match d {
                    Done::Written { count, errors } => {
                        w.pending = w.pending.saturating_sub(1);
                        if let Some(e) = errors.first() {
                            msgs.push((tr!("XMP schreiben fehlgeschlagen: {e}", e), true));
                        } else if count > 0 && w.pending == 0 {
                            msgs.push((trn!(count, "{n} Sidecar aktualisiert", "{n} Sidecars aktualisiert"), false));
                        }
                    }
                    Done::Refreshed => reload_lists = true,
                    Done::Applied { errors } => {
                        applied = true;
                        if let Some(e) = errors.first() {
                            msgs.push((e.clone(), true));
                        }
                    }
                    Done::Unknown(v) => {
                        unknown = Some(v);
                        // neue Gesichter (Suchlauf): ausgeblendete Anzahl neu zählen
                        self.accept_hidden = None;
                    }
                }
            }
            for (m, e) in msgs {
                self.set_status(m, e);
            }
        }
        if applied {
            self.changed = true;
            self.examples = None;
            self.rank_cache = None;
            if !reload_lists {
                self.reload_persons_only();
            }
        }
        if reload_lists {
            self.reload_persons_only();
            if self.suggestions.is_empty() {
                self.reload_suggestions();
            }
            self.rank_cache = None;
            if !self.unknown_loading {
                // Liste nicht unter den Händen umsortieren: erst beim nächsten Öffnen bzw. Aktualisieren
                self.unknown_stale = true;
            }
        }
        if let Some(v) = unknown {
            self.unknown = v;
            self.unknown_loading = false;
            self.unknown_stale = false;
            self.anchor = None;
            if self.tab == Tab::Unknown {
                let ids: HashSet<i64> = self.unknown.iter().map(|f| f.id).collect();
                self.selected.retain(|id| ids.contains(id));
            }
        }
        if self.refresh_at.is_some_and(|t| Instant::now() >= t) {
            self.refresh_at = None;
            if let Some(w) = &mut self.worker {
                w.send(Job::Refresh);
            }
        }
        // Scan fertig?
        if let Some(s) = &self.scan {
            let p = s.snapshot();
            if p.finished {
                let msg = match (&p.error, p.cancelled) {
                    (Some(e), _) => (tr!("Gesichtersuche fehlgeschlagen: {e}", e), true),
                    (None, true) => (tr!("Gesichtersuche abgebrochen").to_string(), false),
                    (None, false) => {
                        let mut m = tr!(
                            "Gesichtersuche fertig: {done} Aufnahmen untersucht, {faces} Gesichter gefunden, {imported} Namen aus Sidecars",
                            done = p.done,
                            faces = p.faces,
                            imported = p.imported
                        );
                        if p.skipped > 0 {
                            m.push_str(&tr!(", {n} unverändert übersprungen", n = p.skipped));
                        }
                        (m, false)
                    }
                };
                self.scan = None;
                self.changed = true;
                self.scan_done = Some((msg.0.clone(), msg.1));
                self.set_status(msg.0, msg.1);
                if let Some(t) = &mut self.thumbs {
                    t.forget_failed();
                }
                self.dirty = true;
            }
        }
        if let Some(scope) = self.start_scope.take() {
            self.start_scan(ctx, scope);
        }
    }

    fn start_scan(&mut self, ctx: &egui::Context, scope: Scope) {
        if self.scan.is_some() {
            self.set_status(tr!("Es läuft bereits eine Gesichtersuche"), true);
            return;
        }
        let ctx = ctx.clone();
        self.scan = Some(ScanJob::start(scope, fotocore::paths::library_path(), move || ctx.request_repaint()));
    }

    fn chosen_scope(&self) -> Option<Scope> {
        match &self.scope {
            ScopeChoice::All => Some(Scope::All),
            ScopeChoice::Current => self.current_folder.clone().map(|path| Scope::Folder { path, recursive: self.recursive }),
            ScopeChoice::Picked(p) => Some(Scope::Folder { path: p.clone(), recursive: self.recursive }),
        }
    }

    // -----------------------------------------------------------------------
    // Aktionen
    // -----------------------------------------------------------------------

    fn accept(&mut self, ids: &[i64]) {
        let mut by_person: HashMap<i64, Vec<i64>> = HashMap::new();
        for f in self.suggestions.iter().filter(|f| ids.contains(&f.id)) {
            if let Some(p) = f.suggested_id {
                by_person.entry(p).or_default().push(f.id);
            }
        }
        let label = trn!(ids.len(), "{n} Vorschlag übernommen", "{n} Vorschläge übernommen");
        let all: Vec<i64> = by_person.values().flatten().copied().collect();
        let persons: Vec<i64> = by_person.keys().copied().collect();
        self.apply(tk!("Übernehmen"), Box::new(move |lib| {
            activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Faces, &label, &all, &persons, |lib| {
                let mut groups = Vec::new();
                for (pid, ids) in by_person {
                    groups.extend(faces::assign(lib, &ids, pid)?);
                }
                Ok((groups, Vec::new()))
            })
        }));
        self.remove_faces(ids);
        self.refresh_soon();
        self.set_status(tr!("{n} übernommen", n = ids.len()), false);
    }

    fn reject(&mut self, ids: &[i64]) {
        let v = ids.to_vec();
        let label = trn!(ids.len(), "{n} Vorschlag abgelehnt", "{n} Vorschläge abgelehnt");
        let persons: Vec<i64> = self.suggestions.iter().filter(|f| ids.contains(&f.id)).filter_map(|f| f.suggested_id).collect();
        self.apply(tk!("Ablehnen"), Box::new(move |lib| {
            activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Faces, &label, &v, &persons, |lib| faces::reject_suggestions(lib, &v).map(|_| (Vec::new(), Vec::new())))
        }));
        self.remove_faces(ids);
        self.refresh_soon();
        self.set_status(tr!("{n} abgelehnt", n = ids.len()), false);
    }

    fn ignore(&mut self, ids: &[i64]) {
        let v = ids.to_vec();
        let label = trn!(ids.len(), "{n} Gesicht ignoriert", "{n} Gesichter ignoriert");
        self.apply(tk!("Ignorieren"), Box::new(move |lib| {
            activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Faces, &label, &v, &[], |lib| faces::ignore_faces(lib, &v).map(|g| (g, Vec::new())))
        }));
        // ändert keine anderen Vorschläge: nicht neu berechnen
        self.remove_faces(ids);
        self.set_status(tr!("{n} ignoriert", n = ids.len()), false);
    }

    /// Library-Änderung im Hintergrund ausführen (die Oberfläche aktualisiert sich vorab
    /// selbst); danach werden Sidecars geschrieben und die Personenliste neu geladen.
    fn apply(&mut self, what: &str, op: worker::DbOp) {
        if let Some(w) = &mut self.worker {
            w.send(Job::Apply { what: what.to_string(), op });
            return;
        }
        let Some(lib) = self.lib() else { return };
        match op(lib) {
            Ok(g) => self.write(g, Vec::new()),
            Err(e) => self.set_status(format!("{}: {e:#}", i18n::t(what)), true),
        }
        self.reload_persons_only();
    }

    /// Gesichter aus allen angezeigten Listen nehmen (Cursor bleibt an der Stelle).
    fn remove_faces(&mut self, ids: &[i64]) {
        self.changed = true;
        let removed_before = self.suggestions.iter().take(self.cursor).filter(|f| ids.contains(&f.id)).count();
        self.cursor -= removed_before.min(self.cursor);
        self.suggestions.retain(|f| !ids.contains(&f.id));
        self.cursor = self.cursor.min(self.suggestions.len().saturating_sub(1));
        self.unknown.retain(|f| !ids.contains(&f.id));
        if let Some((_, v)) = &mut self.accept_preview {
            v.retain(|f| !ids.contains(&f.id));
        }
        self.person_faces.retain(|f| !ids.contains(&f.id));
        self.selected.retain(|id| !ids.contains(id));
        self.anchor = None;
    }

    fn unassign(&mut self, ids: &[i64]) {
        let v = ids.to_vec();
        let name = self.sel_person.and_then(|p| self.names.get(&p).cloned()).unwrap_or_default();
        let label = trn!(ids.len(), "{n} Gesicht von {name} entfernt", "{n} Gesichter von {name} entfernt", name);
        let persons: Vec<i64> = self.sel_person.into_iter().collect();
        self.apply(tk!("Entfernen"), Box::new(move |lib| {
            activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Faces, &label, &v, &persons, |lib| faces::unassign(lib, &v).map(|g| (g, Vec::new())))
        }));
        self.person_faces.retain(|f| !ids.contains(&f.id));
        self.selected.retain(|id| !ids.contains(id));
        self.examples = None;
        self.rank_cache = None;
        self.unknown_stale = true;
        self.refresh_soon();
    }

    /// Gesichter einer Person zuordnen (vorhandene oder neu angelegte).
    fn assign_to(&mut self, ids: &[i64], pick: Pick) {
        if ids.is_empty() {
            return;
        }
        let name = match &pick {
            Pick::Existing(id) => self.names.get(id).cloned().unwrap_or_default(),
            Pick::New(n) => n.trim().to_string(),
        };
        let label = trn!(ids.len(), "{n} Gesicht → {name}", "{n} Gesichter → {name}", name);
        let Some(lib) = self.lib() else { return };
        let mut pid = 0;
        let persons: Vec<i64> = match &pick {
            Pick::Existing(id) => vec![*id],
            Pick::New(_) => Vec::new(),
        };
        let res = activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Faces, &label, ids, &persons, |lib| {
            let (p, created) = match &pick {
                Pick::Existing(id) => (*id, Vec::new()),
                Pick::New(n) => {
                    let had = faces::person_by_name_any(lib, n)?;
                    let p = faces::get_or_create_person(lib, n)?;
                    (p, if had.is_some() { Vec::new() } else { vec![p] })
                }
            };
            pid = p;
            Ok((faces::assign(lib, ids, p)?, created))
        })
        .map(|g| (pid, g));
        match res {
            Ok((pid, g)) => {
                self.write(g, Vec::new());
                self.remove_faces(ids);
                self.reload_persons_only();
                if self.sel_person == Some(pid) {
                    self.reload_person_faces();
                }
                self.named_since_refresh += ids.len();
                self.examples = None;
                self.rank_cache = None;
                let name = self.names.get(&pid).cloned().unwrap_or_default();
                self.set_status(trn!(ids.len(), "{n} Gesicht → {name}", "{n} Gesichter → {name}", name), false);
            }
            Err(e) => self.set_status(tr!("Zuordnen fehlgeschlagen: {e}", e = format!("{e:#}")), true),
        }
    }

    /// Personen für die Gesichter, ähnlichste zuerst; Personen ohne Vergleichsgesichter
    /// (Wert NaN) dahinter nach Name.
    fn ranked(&mut self, ids: &[i64]) -> Vec<(i64, f32)> {
        let mut key: Vec<i64> = ids.to_vec();
        key.sort_unstable();
        if let Some((k, r)) = &self.rank_cache
            && *k == key
        {
            return r.clone();
        }
        if self.examples.is_none() {
            let ex = self.lib().and_then(|l| faces::person_examples(l, 300).ok()).unwrap_or_default();
            self.examples = Some(ex);
        }
        // höchstens ~40 Gesichter (gleichmäßig verteilt) in die Rechnung
        let step = (key.len() / 40).max(1);
        let sample: Vec<i64> = key.iter().step_by(step).copied().collect();
        let embs = self.lib().and_then(|l| faces::embeddings(l, &sample).ok()).unwrap_or_default();
        let mut r = faces::rank_persons(&embs, self.examples.as_deref().unwrap_or(&[]), 3);
        let visible: HashSet<i64> = self.persons.iter().filter(|p| !p.ignored).map(|p| p.id).collect();
        r.retain(|(id, _)| visible.contains(id));
        let rest: Vec<(i64, f32)> = self.persons.iter().filter(|p| !p.ignored && !r.iter().any(|(id, _)| *id == p.id)).map(|p| (p.id, f32::NAN)).collect();
        r.extend(rest);
        self.rank_cache = Some((key, r.clone()));
        r
    }

    /// Namensfeld mit Personenvorschlägen (nach Ähnlichkeit zu `ids`, beim Tippen gefiltert);
    /// eine neue Person lässt sich immer anlegen. Pfeiltasten wählen, Enter übernimmt.
    fn person_picker(&mut self, ui: &mut egui::Ui, in_menu: bool, ids: &[i64], max: usize) -> Option<Pick> {
        let ranked = self.ranked(ids);
        let mut text = std::mem::take(if in_menu { &mut self.menu_text } else { &mut self.assign_text });
        let hl_id = egui::Id::unique(("person-picker-hl", in_menu));
        let mut hl: usize = ui.data(|d| d.get_temp(hl_id)).unwrap_or(0);
        let r = ui.add(fotocore::ui_kit::text_field(&mut text).hint_text(tr!("Name eingeben …")).desired_width(if in_menu { 260.0 } else { f32::INFINITY }));
        if in_menu && self.menu_focus {
            r.request_focus();
            self.menu_focus = false;
        }
        if r.changed() {
            hl = 0;
        }
        let typed = text.trim().to_string();
        let low = typed.to_lowercase();
        let mut entries: Vec<(Pick, String, f32)> = ranked
            .iter()
            .filter_map(|(id, s)| self.names.get(id).map(|n| (*id, n, *s)))
            .filter(|(_, n, _)| low.is_empty() || n.to_lowercase().contains(&low))
            .take(max)
            .map(|(id, n, s)| (Pick::Existing(id), n.clone(), s))
            .collect();
        if let Some(i) = entries.iter().position(|e| e.1.to_lowercase() == low) {
            let e = entries.remove(i);
            entries.insert(0, e);
        }
        let exact = !low.is_empty() && entries.first().is_some_and(|e| e.1.to_lowercase() == low);
        if !typed.is_empty() && !exact {
            entries.push((Pick::New(typed.clone()), tr!("+ Neue Person „{name}“", name = &typed), f32::NAN));
        }
        hl = hl.min(entries.len().saturating_sub(1));
        if r.has_focus() {
            let (up, down) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown)));
            if up {
                hl = hl.saturating_sub(1);
            }
            if down {
                hl = (hl + 1).min(entries.len().saturating_sub(1));
            }
        }
        let mut picked = (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !entries.is_empty()).then_some(hl);
        if entries.is_empty() {
            ui.label(RichText::new(tr!("Noch keine Personen – Namen eingeben")).color(st::FAINT));
        }
        for (i, (p, label, s)) in entries.iter().enumerate() {
            let new = matches!(p, Pick::New(_));
            let mut t = RichText::new(label.as_str()).color(if new { st::ACCENT } else { st::TEXT });
            if new {
                t = t.strong();
            }
            let folder = match p {
                Pick::Existing(id) => self.person_folder.get(id).cloned(),
                Pick::New(_) => None,
            };
            let resp = ui.horizontal(|ui| {
                let resp = ui.selectable_label(i == hl, t);
                // Ordner klein dahinter: unterscheidet gleichnamige Personen
                if let Some(f) = &folder {
                    ui.label(RichText::new(f).color(st::FAINT).size(font::CAPTION));
                }
                if !s.is_nan() {
                    ui.label(RichText::new(format!("{:.0} %", s * 100.0)).color(st::FAINT).size(font::CAPTION));
                }
                resp
            });
            if resp.inner.clicked() {
                picked = Some(i);
            }
        }
        ui.data_mut(|d| d.insert_temp(hl_id, hl));
        match picked.and_then(|i| entries.into_iter().nth(i)) {
            Some((p, _, _)) => {
                ui.data_mut(|d| d.insert_temp(hl_id, 0usize));
                Some(p)
            }
            None => {
                *(if in_menu { &mut self.menu_text } else { &mut self.assign_text }) = text;
                None
            }
        }
    }

    /// Ziel eines Kontextmenüs: die Auswahl, wenn das Gesicht dazugehört, sonst nur dieses.
    fn menu_targets(&self, f: &Face) -> Vec<i64> {
        if self.selected.contains(&f.id) { self.selected.iter().copied().collect() } else { vec![f.id] }
    }

    /// Kontextmenü eines Gesichts: Person zuordnen, ignorieren, Foto zeigen.
    fn assign_menu(&mut self, ui: &mut egui::Ui, f: &Face) {
        let ids = self.menu_targets(f);
        let n = ids.len();
        ui.label(RichText::new(if n == 1 { tr!("Zuordnen zu …").to_string() } else { tr!("{n} Gesichter zuordnen zu …", n) }).color(st::MUTED));
        if let Some(p) = self.person_picker(ui, true, &ids, 8) {
            self.assign_to(&ids, p);
            ui.close();
            return;
        }
        ui.separator();
        let t = if n == 1 { tr!("Gesicht ignorieren").to_string() } else { tr!("{n} Gesichter ignorieren", n) };
        if ui.button(t).on_hover_text(tr!("Kein Personenbezug, kommt in keinen Vorschlägen mehr vor (z. B. Fremde, Fehlerkennungen)")).clicked() {
            self.ignore(&ids);
            ui.close();
        }
        if self.accept_preview.is_some() && ui.button(trn!(n, "Trotzdem zeigen", "{n} trotzdem zeigen")).on_hover_text(keep_hint()).clicked() {
            self.keep(&ids);
            ui.close();
        }
        if ui.button(tr!("Foto zeigen")).clicked() {
            self.pending_open = Some(f.path.clone());
            ui.close();
        }
    }

    /// Rechtsklick: Gesicht auswählen (falls nicht schon ausgewählt), Menü-Eingabe leeren.
    fn on_secondary(&mut self, f: &Face, resp: &egui::Response) {
        if resp.secondary_clicked() {
            if !self.selected.contains(&f.id) {
                self.selected.clear();
                self.selected.insert(f.id);
            }
            self.menu_text.clear();
            self.menu_focus = true;
        }
    }

    fn rename_person(&mut self, id: i64) {
        let name = self.rename.trim().to_string();
        let old = self.names.get(&id).cloned().unwrap_or_default();
        let label = tr!("Person umbenannt: {old} → {name}", old, name);
        let Some(lib) = self.lib() else { return };
        let res = activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[id], |lib| {
            faces::rename_person(lib, id, &name)?;
            Ok((faces::groups_of_person(lib, id)?, Vec::new()))
        });
        match res {
            Ok(g) => {
                self.write(g, Vec::new());
                self.set_status(tr!("Umbenannt in „{name}“", name), false);
                self.reload_persons_only();
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    fn save_keywords(&mut self, id: i64) {
        let old: Vec<String> = self.persons.iter().find(|p| p.id == id).map(|p| p.keywords.clone()).unwrap_or_default();
        let new = faces::split_keywords(&self.keywords);
        let label = tr!("Stichwörter von {name} geändert", name = self.names.get(&id).cloned().unwrap_or_default());
        let Some(lib) = self.lib() else { return };
        let res = activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[id], |lib| {
            faces::set_person_keywords(lib, id, &new)?;
            Ok((faces::groups_of_person(lib, id)?, Vec::new()))
        });
        match res {
            Ok(g) => {
                let n = g.len();
                self.write(g, old);
                self.set_status(trn!(n, "Stichwörter gespeichert ({n} Foto wird aktualisiert)", "Stichwörter gespeichert ({n} Fotos werden aktualisiert)"), false);
                self.reload_persons_only();
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    fn set_ignored(&mut self, id: i64, ignored: bool) {
        self.changed = true;
        let name = self.names.get(&id).cloned().unwrap_or_default();
        let label = if ignored { tr!("{name} ignoriert", name) } else { tr!("{name} nicht mehr ignoriert", name) };
        let Some(lib) = self.lib() else { return };
        if let Err(e) = activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[id], |lib| {
            faces::set_person_ignored(lib, id, ignored).map(|_| (Vec::new(), Vec::new()))
        }) {
            self.set_status(format!("{e:#}"), true);
            return;
        }
        self.reload_persons_only();
        self.reload_suggestions();
        self.refresh_soon();
    }

    fn merge(&mut self, from: i64, into: i64) {
        let label = tr!(
            "{from} mit {into} zusammengeführt",
            from = self.names.get(&from).cloned().unwrap_or_default(),
            into = self.names.get(&into).cloned().unwrap_or_default()
        );
        let Some(lib) = self.lib() else { return };
        match activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[from, into], |lib| faces::merge_persons(lib, from, into).map(|g| (g, Vec::new()))) {
            Ok(g) => {
                self.write(g, Vec::new());
                self.sel_person = Some(into);
                self.reload_persons_only();
                self.fill_person_fields();
                self.reload_person_faces();
                self.refresh_soon();
                self.set_status(tr!("Personen zusammengeführt"), false);
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    fn delete_person(&mut self, id: i64) {
        let kws: Vec<String> = self.persons.iter().find(|p| p.id == id).map(|p| p.keywords.clone()).unwrap_or_default();
        let label = tr!("Person {name} gelöscht", name = self.names.get(&id).cloned().unwrap_or_default());
        let Some(lib) = self.lib() else { return };
        match activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[id], |lib| faces::delete_person(lib, id).map(|g| (g, Vec::new()))) {
            Ok(g) => {
                self.write(g, kws);
                self.sel_person = None;
                self.dirty = true;
                self.set_status(tr!("Person gelöscht – ihre Gesichter sind wieder unbekannt"), false);
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    // -----------------------------------------------------------------------
    // Oberfläche
    // -----------------------------------------------------------------------

    /// Jeden Frame, auch wenn der Tab nicht angezeigt wird: Hintergrundarbeit abholen.
    pub fn tick(&mut self, ctx: &egui::Context, current_folder: Option<&Path>) {
        self.current_folder = current_folder.map(Path::to_path_buf);
        if self.thumbs.is_none() {
            self.thumbs = Some(Thumbs::new(ctx.clone()));
            self.worker = Some(Worker::new(ctx.clone()));
        }
        self.poll(ctx);
        if self.scan.is_some() || self.worker.as_ref().is_some_and(|w| w.pending > 0) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// Inhalt des Tabs „Personen“; liefert Wünsche an das Hauptfenster.
    pub fn ui_tab(&mut self, ui: &mut egui::Ui) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.dirty {
            self.reload();
        }
        // Hook vor der Oberfläche: eingespeiste Tasten wirken im selben Frame
        self.run_shots(ui.ctx());
        self.ui(ui, &mut actions);
        actions
    }

    /// Möchte der Tab angezeigt werden? (setzt den Wunsch zurück)
    pub fn take_open(&mut self) -> bool {
        std::mem::take(&mut self.open)
    }

    /// Wurden Gesichter oder Personen geändert? (setzt zurück)
    /// Schreibt der Worker noch Änderungen (Zuordnungen, Sidecars)?
    pub fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.pending > 0)
    }

    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Alles neu laden (nach Änderungen außerhalb des Personen-Fensters).
    pub fn reload_all(&mut self) {
        self.reload();
    }

    /// Vor dem Öffnen eines Gesichtsmenüs (Einzelbild): Eingabe leeren, Fokus ins Namensfeld.
    pub fn prepare_menu(&mut self) {
        self.menu_text.clear();
        self.menu_focus = true;
    }

    /// Menü eines Gesichts in der Einzelbildansicht: Vorschlag bestätigen/ablehnen,
    /// Zuordnung ändern oder aufheben, einer (neuen) Person zuordnen, ignorieren.
    pub fn face_menu(&mut self, ui: &mut egui::Ui, f: &Face) {
        if self.dirty {
            self.reload();
        }
        ui.set_min_width(260.0);
        let name = |id: Option<i64>| id.and_then(|i| self.label(i));
        match f.state.as_str() {
            faces::STATE_CONFIRMED => {
                let n = name(f.person_id).unwrap_or_default();
                ui.label(RichText::new(&n).font(st::semibold(font::BODY)).color(st::TEXT));
                if ui.button(tr!("Nicht {name}", name = &n)).on_hover_text(tr!("Zuordnung aufheben; wird für dieses Gesicht nicht mehr vorgeschlagen")).clicked() {
                    self.unassign(&[f.id]);
                    ui.close();
                    return;
                }
                if let Some(pid) = f.person_id
                    && ui.button(tr!("Als Personenbild verwenden")).clicked()
                {
                    self.set_cover(pid, Some(f.id));
                    ui.close();
                    return;
                }
            }
            faces::STATE_SUGGESTED => {
                let n = name(f.suggested_id).unwrap_or_default();
                let pct = f.suggested_score.map(|s| format!(" ({:.0} %)", s * 100.0)).unwrap_or_default();
                ui.label(RichText::new(tr!("Vorschlag: {name}{pct}", name = &n, pct)).font(st::semibold(font::BODY)).color(st::TEXT));
                if ui.button(RichText::new(tr!("✔ Ist {name}", name = &n)).color(st::PICK)).clicked()
                    && let Some(pid) = f.suggested_id
                {
                    self.assign_to(&[f.id], Pick::Existing(pid));
                    self.refresh_soon();
                    ui.close();
                    return;
                }
                if ui.button(RichText::new(tr!("✖ Ist nicht {name}", name = &n)).color(st::REJECT)).on_hover_text(tr!("Diese Person wird für das Gesicht nicht mehr vorgeschlagen")).clicked() {
                    self.reject(&[f.id]);
                    ui.close();
                    return;
                }
            }
            faces::STATE_HIDDEN => {
                ui.label(RichText::new(tr!("Erkanntes Gesicht")).font(st::semibold(font::BODY)).color(st::TEXT));
            }
            _ => {
                ui.label(RichText::new(tr!("Unbekanntes Gesicht")).font(st::semibold(font::BODY)).color(st::TEXT));
            }
        }
        ui.separator();
        let t = if f.state == faces::STATE_CONFIRMED { tr!("Andere Person …") } else { tr!("Zuordnen zu …") };
        ui.label(RichText::new(t).color(st::MUTED));
        if let Some(p) = self.person_picker(ui, true, &[f.id], 8) {
            self.assign_to(&[f.id], p);
            ui.close();
            return;
        }
        // Gesicht einer ausgeblendeten Person: nur neu zuordnen, nicht ignorieren
        if f.state == faces::STATE_HIDDEN {
            return;
        }
        ui.separator();
        if ui.button(tr!("Gesicht ignorieren")).on_hover_text(tr!("Kein Personenbezug, kommt in keinen Vorschlägen mehr vor (z. B. Fremde, Fehlerkennungen)")).clicked() {
            self.ignore(&[f.id]);
            ui.close();
        }
    }

    /// Personenbild festlegen (`None` = automatisch).
    fn set_cover(&mut self, person: i64, face: Option<i64>) {
        let label = tr!("Personenbild von {name} geändert", name = self.names.get(&person).cloned().unwrap_or_default());
        let Some(lib) = self.lib() else { return };
        match activity::faces_change(lib, activity::FOTOLIB, activity::Kind::Person, &label, &[], &[person], |lib| {
            faces::set_person_cover(lib, person, face).map(|_| (Vec::new(), Vec::new()))
        }) {
            Ok(_) => {
                self.reload_persons_only();
                self.changed = true;
                self.set_status(if face.is_some() { tr!("Personenbild festgelegt") } else { tr!("Personenbild wieder automatisch") }, false);
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let bar = |m: egui::Margin| egui::Frame::new().fill(st::PANEL).inner_margin(m);
        egui::Panel::top("faces-top")
            .exact_size(fotocore::theme::size::TOOLBAR + 4.0)
            .frame(bar(egui::Margin::symmetric(space::M as i8, 0)))
            .show(ui, |ui| self.ui_top(ui));
        egui::Panel::bottom("faces-status")
            .exact_size(fotocore::theme::size::STATUSBAR)
            .frame(bar(egui::Margin::symmetric(space::M as i8, 0)))
            .show(ui, |ui| self.ui_status(ui));
        match self.tab {
            Tab::Persons => self.ui_persons(ui, actions),
            Tab::Suggestions => self.ui_suggestions(ui, actions),
            Tab::Unknown => self.ui_unknown(ui, actions),
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let n_sug: i64 = self.persons.iter().filter(|p| !p.ignored).map(|p| p.suggested).sum();
            let unknown = if self.unknown_stale && self.unknown.is_empty() { String::new() } else { format!(" ({})", self.unknown.len()) };
            let tabs = [
                (tr!("Personen ({n})", n = self.persons.iter().filter(|p| !p.ignored).count()), tr!("Personen verwalten")),
                (tr!("Vorschläge ({n})", n = n_sug), tr!("Vorgeschlagene Gesichter übernehmen oder ablehnen")),
                (format!("{}{unknown}", tr!("Unbekannt")), tr!("Unbekannte Gesichter nach Ähnlichkeit – markieren und Personen zuordnen")),
            ];
            let items: Vec<(&str, &str)> = tabs.iter().map(|(a, b)| (a.as_str(), *b)).collect();
            let cur = match self.tab {
                Tab::Persons => 0,
                Tab::Suggestions => 1,
                Tab::Unknown => 2,
            };
            if let Some(i) = st::segmented(ui, &items, cur) {
                self.tab = [Tab::Persons, Tab::Suggestions, Tab::Unknown][i];
                self.selected.clear();
                self.anchor = None;
                if self.tab == Tab::Persons {
                    self.scroll_to_person = true;
                }
                if self.tab == Tab::Suggestions {
                    self.reload_suggestions();
                }
                if self.tab == Tab::Unknown && self.unknown_stale && !self.unknown_loading {
                    self.request_unknown(false);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(job) = &self.scan {
                    if ui.button(tr!("Abbrechen")).clicked() {
                        job.cancel();
                    }
                    let p = job.snapshot();
                    let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(frac).desired_width(180.0).text(format!("{}/{}", p.done, p.total)));
                } else {
                    let scope = self.chosen_scope();
                    let r = ui.add_enabled(scope.is_some(), egui::Button::new(RichText::new(tr!("Gesichter suchen")).strong()));
                    let r = r.on_hover_text(tr!("Neue und geänderte Fotos untersuchen; schon untersuchte werden übersprungen.\nNamen aus Lightroom/digiKam (XMP) werden übernommen."));
                    if r.clicked()
                        && let Some(s) = scope
                    {
                        self.start_scope = Some(s);
                    }
                    if !matches!(self.scope, ScopeChoice::All) {
                        ui.checkbox(&mut self.recursive, tr!("mit Unterordnern"));
                    }
                    let cur_name = self.current_folder.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
                    let label = match &self.scope {
                        ScopeChoice::All => tr!("Ganze Library").to_string(),
                        ScopeChoice::Current => tr!("Aktueller Ordner: {name}", name = cur_name.clone().unwrap_or_else(|| "–".into())),
                        ScopeChoice::Picked(p) => tr!("Ordner: {name}", name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string())),
                    };
                    egui::ComboBox::from_id_salt("faces-scope").width(240.0).selected_text(label).show_ui(ui, |ui| {
                        if ui.selectable_label(self.scope == ScopeChoice::All, tr!("Ganze Library")).clicked() {
                            self.scope = ScopeChoice::All;
                        }
                        if let Some(n) = &cur_name
                            && ui.selectable_label(self.scope == ScopeChoice::Current, tr!("Aktueller Ordner: {name}", name = n)).clicked()
                        {
                            self.scope = ScopeChoice::Current;
                        }
                        if ui.selectable_label(matches!(self.scope, ScopeChoice::Picked(_)), tr!("Ordner wählen …")).clicked()
                            && let Some(dir) = rfd::FileDialog::new().set_title(tr!("Gesichter in diesem Ordner suchen")).pick_folder()
                        {
                            self.scope = ScopeChoice::Picked(PathBuf::from(dir.to_string_lossy().trim_end_matches('\\')));
                        }
                    });
                    ui.label(RichText::new(tr!("Umfang")).color(st::MUTED));
                }
            });
        });
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            if let Some(job) = &self.scan {
                let p = job.snapshot();
                // Stufentexte kommen aus fotofaces; t() übersetzt sie, sobald sie in einer Tabelle stehen
                let mut t = i18n::t(&p.stage).to_string();
                if p.faces > 0 {
                    t.push_str(" · ");
                    t.push_str(&trn!(p.faces, "{n} Gesicht", "{n} Gesichter"));
                }
                if p.rate > 0.0 {
                    t.push_str(" · ");
                    t.push_str(&tr!("{rate} Fotos/s", rate = i18n::decimal(p.rate as f64, 1)));
                }
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(RichText::new(t).color(st::TEXT));
            } else if let Some((t, err, at)) = &self.status
                && at.elapsed() < Duration::from_secs(12)
            {
                ui.label(RichText::new(t).color(if *err { st::REJECT } else { st::MUTED }));
            } else if !fotofaces::models::present() {
                ui.label(RichText::new(tr!("Beim ersten „Gesichter suchen“ werden die Erkennungsmodelle geladen (YuNet + SFace, ca. 39 MB).")).color(st::FAINT));
            } else {
                ui.label(RichText::new(tr!("Klick = auswählen · Strg/Umschalt+Klick = mehrere · Rechtsklick = Person zuordnen · Doppelklick = Foto im Einzelbild zeigen")).color(st::FAINT));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(w) = &self.worker
                    && w.pending > 0
                {
                    ui.label(RichText::new(tr!("XMP wird geschrieben … ({n})", n = w.pending)).color(st::INFO));
                }
            });
        });
    }

    fn thumb(&mut self, f: &Face) -> Option<TextureHandle> {
        self.thumbs.as_mut().and_then(|t| t.get(f))
    }

    // ----- Personen --------------------------------------------------------

    fn ui_persons(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::Panel::left("faces-person-list")
            .default_size(290.0)
            .size_range(180.0..=800.0)
            .frame(egui::Frame::new().fill(st::PANEL).inner_margin(egui::Margin::same(space::S as i8)))
            .show(ui, |ui| self.ui_person_list(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(st::CANVAS).inner_margin(egui::Margin::same(space::M as i8))).show(ui, |ui| {
            let Some(id) = self.sel_person else {
                hint(ui, tr!("Keine Person ausgewählt"), tr!("Unter „Unbekannt“ Gesichter benennen – oder zuerst „Gesichter suchen“."));
                return;
            };
            let Some(p) = self.persons.iter().find(|p| p.id == id).cloned() else { return };
            self.ui_person_detail(ui, &p, actions);
        });
    }

    /// Personenliste mit Ordnern. Personen und Ordner lassen sich per Drag & Drop
    /// umsortieren; eine Person auf einen Ordnerkopf ziehen = in diesen Ordner.
    fn ui_person_list(&mut self, ui: &mut egui::Ui) {
        ui.add(fotocore::ui_kit::text_field(&mut self.person_filter).hint_text(tr!("🔍 Person suchen …")).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.show_ignored, tr!("Ausgeblendete zeigen"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(tr!("+ Ordner")).on_hover_text(tr!("Ordner anlegen, z. B. „Familie“ – Personen per Drag & Drop einordnen")).clicked() {
                    self.new_folder = Some(String::new());
                }
            });
        });
        if let Some(mut name) = self.new_folder.take() {
            let r = ui.add(fotocore::ui_kit::text_field(&mut name).hint_text(tr!("Name des Ordners, Enter")).desired_width(f32::INFINITY));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let (enter, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
            if r.lost_focus() && enter && !name.trim().is_empty() {
                let n = name.clone();
                self.folder_op(tk!("Ordner anlegen"), |lib| faces::create_person_folder(lib, &n).map(|_| ()));
            } else if !(esc || r.lost_focus()) {
                self.new_folder = Some(name);
            }
        }
        ui.add_space(space::XS);

        let filter = self.person_filter.trim().to_lowercase();
        let searching = !filter.is_empty();
        let visible: Vec<Person> = self
            .persons
            .iter()
            .filter(|p| (self.show_ignored || !p.ignored) && (!searching || p.name.to_lowercase().contains(&filter)))
            .cloned()
            .collect();
        if self.persons.is_empty() {
            ui.label(RichText::new(tr!("Noch keine Personen")).color(st::FAINT));
        }
        // Abschnitte: Ordner in ihrer Reihenfolge, dann „Ohne Ordner“
        let known: HashSet<i64> = self.folders.iter().map(|f| f.id).collect();
        let mut sections: Vec<(Option<i64>, String)> = self.folders.iter().map(|f| (Some(f.id), f.name.clone())).collect();
        sections.push((None, tr!("Ohne Ordner").to_string()));
        let has_folders = !self.folders.is_empty();

        let mut op: Option<ListOp> = None;
        egui::ScrollArea::vertical().id_salt("person-list").auto_shrink([false, false]).show(ui, |ui| {
            for (folder, name) in &sections {
                let members: Vec<&Person> = visible.iter().filter(|p| p.folder.filter(|f| known.contains(f)) == *folder).collect();
                if searching && members.is_empty() {
                    continue;
                }
                let open = searching || !self.collapsed.contains(folder);
                if has_folders && let Some(o) = self.folder_header(ui, *folder, name, members.len(), open) {
                    op = Some(o);
                }
                if !open {
                    continue;
                }
                if members.is_empty() && folder.is_some() {
                    ui.label(RichText::new(format!("    {}", tr!("leer – Personen hierher ziehen"))).color(st::FAINT).size(font::CAPTION));
                }
                for (i, p) in members.iter().enumerate() {
                    let next = members.get(i + 1).map(|n| n.id);
                    if let Some(o) = self.person_row(ui, p, *folder, next) {
                        op = Some(o);
                    }
                }
                ui.add_space(space::XS);
            }
        });
        // Vorschau beim Ziehen
        if let Some(pointer) = ui.ctx().pointer_latest_pos() {
            let label = if let Some(d) = egui::DragAndDrop::payload::<DragPerson>(ui.ctx()) {
                self.names.get(&d.0).cloned()
            } else {
                egui::DragAndDrop::payload::<DragFolder>(ui.ctx()).and_then(|d| self.folders.iter().find(|f| f.id == d.0).map(|f| format!("📁 {}", f.name)))
            };
            if let Some(label) = label {
                let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("person-drag")));
                st::chip(&painter, pointer + Vec2::new(14.0, 4.0), Align2::LEFT_TOP, &label, st::TEXT, FontId::proportional(font::BODY));
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        match op {
            Some(ListOp::MovePerson { person, folder, before }) => {
                self.folder_op(tk!("Person verschieben"), |lib| faces::move_person(lib, person, folder, before));
                self.collapsed.remove(&folder);
            }
            Some(ListOp::MoveFolder { folder, before }) => self.folder_op(tk!("Ordner verschieben"), |lib| faces::move_person_folder(lib, folder, before)),
            Some(ListOp::Toggle(f)) => {
                if !self.collapsed.remove(&f) {
                    self.collapsed.insert(f);
                }
            }
            Some(ListOp::Rename(id, name)) => self.folder_op(tk!("Ordner umbenennen"), |lib| faces::rename_person_folder(lib, id, &name)),
            Some(ListOp::Delete(id)) => self.folder_op(tk!("Ordner löschen"), |lib| faces::delete_person_folder(lib, id)),
            Some(ListOp::Select(id)) if self.sel_person != Some(id) => {
                self.select_person(id);
                self.selected.clear();
            }
            Some(ListOp::Select(_)) | None => {}
        }
    }

    /// Kopfzeile eines Ordners: Klick klappt auf/zu, Doppelklick benennt um,
    /// Rechtsklick: Menü (auch „Nach oben/unten“); nimmt gezogene Personen und Ordner an.
    /// Ein Ordner, der auf einem Kopf abgelegt wird, landet davor – auf „Ohne Ordner“ am Ende.
    fn folder_header(&mut self, ui: &mut egui::Ui, folder: Option<i64>, name: &str, count: usize, open: bool) -> Option<ListOp> {
        let h = 28.0;
        // Umbenennen: Eingabefeld statt Kopfzeile
        if let (Some(id), Some((eid, text))) = (folder, self.folder_edit.as_mut())
            && id == *eid
        {
            let r = ui.add(fotocore::ui_kit::text_field(text).desired_width(f32::INFINITY));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            if r.lost_focus() {
                let enter = ui.input(|i| i.key_pressed(Key::Enter));
                let text = text.trim().to_string();
                self.folder_edit = None;
                if enter && !text.is_empty() && text != name {
                    return Some(ListOp::Rename(id, text));
                }
            }
            return None;
        }
        let sense = if folder.is_some() { Sense::click_and_drag() } else { Sense::click() };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), sense);
        let painter = ui.painter_at(rect);
        // Nachbarn für „nach oben/unten“ (before = Ordner, vor dem er danach steht)
        let pos = folder.and_then(|id| self.folders.iter().position(|f| f.id == id));
        let up = pos.and_then(|i| i.checked_sub(1)).map(|i| self.folders[i].id);
        let down = pos.filter(|&i| i + 1 < self.folders.len()).map(|i| self.folders.get(i + 2).map(|f| f.id));
        // Pfeile ▲▼ links der Anzahl (dezent; hell beim Überfahren)
        let up_rect = Rect::from_center_size(egui::pos2(rect.right() - 62.0, rect.center().y), Vec2::new(20.0, h));
        let down_rect = Rect::from_center_size(egui::pos2(rect.right() - 40.0, rect.center().y), Vec2::new(20.0, h));
        let show_arrows = folder.is_some() && egui::DragAndDrop::payload::<DragFolder>(ui.ctx()).is_none()
            && egui::DragAndDrop::payload::<DragPerson>(ui.ctx()).is_none();
        let person_hover = resp.dnd_hover_payload::<DragPerson>().is_some();
        let folder_hover = resp.dnd_hover_payload::<DragFolder>().is_some_and(|d| Some(d.0) != folder);
        if person_hover {
            painter.rect_filled(rect, radius::MEDIUM, st::accent_alpha(60));
            painter.rect_stroke(rect, radius::MEDIUM, Stroke::new(1.5, st::ACCENT), StrokeKind::Inside);
        } else if folder_hover {
            painter.hline(rect.x_range(), rect.top(), Stroke::new(2.0, st::ACCENT));
        } else if resp.hovered() {
            painter.rect_filled(rect, radius::MEDIUM, st::SURFACE);
        }
        let arrow = if open { "▾" } else { "▸" };
        let icon = if folder.is_some() { "📁" } else { "" };
        painter.text(
            egui::pos2(rect.left() + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            format!("{arrow} {icon} {name}"),
            st::semibold(font::BODY),
            if folder.is_some() { st::TEXT } else { st::MUTED },
        );
        painter.text(egui::pos2(rect.right() - 6.0, rect.center().y), Align2::RIGHT_CENTER, count.to_string(), FontId::proportional(font::CAPTION), st::FAINT);
        if show_arrows {
            for (r, enabled, is_up) in [(up_rect, up.is_some(), true), (down_rect, down.is_some(), false)] {
                let over = enabled && ui.rect_contains_pointer(r);
                if over {
                    painter.rect_filled(r.shrink2(Vec2::new(1.0, 4.0)), radius::SMALL, st::accent_alpha(50));
                }
                let color = if !enabled { st::FAINT.gamma_multiply(0.5) } else if over { st::TEXT } else { st::MUTED };
                let c = r.center();
                let pts = if is_up {
                    vec![c + Vec2::new(-5.0, 3.0), c + Vec2::new(5.0, 3.0), c + Vec2::new(0.0, -3.5)]
                } else {
                    vec![c + Vec2::new(-5.0, -3.0), c + Vec2::new(5.0, -3.0), c + Vec2::new(0.0, 3.5)]
                };
                painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
            }
        }
        if let Some(id) = folder
            && resp.drag_started()
        {
            resp.dnd_set_drag_payload(DragFolder(id));
        }
        let mut out = None;
        if let Some(d) = resp.dnd_release_payload::<DragPerson>() {
            return Some(ListOp::MovePerson { person: d.0, folder, before: None });
        }
        if let Some(d) = resp.dnd_release_payload::<DragFolder>() {
            if Some(d.0) != folder {
                return Some(ListOp::MoveFolder { folder: d.0, before: folder });
            }
            return None;
        }
        let at = resp.interact_pointer_pos();
        let hit = |r: Rect| show_arrows && at.is_some_and(|p| r.contains(p));
        if let Some(id) = folder
            && resp.clicked()
            && (hit(up_rect) || hit(down_rect))
        {
            if hit(up_rect) && up.is_some() {
                out = Some(ListOp::MoveFolder { folder: id, before: up });
            } else if hit(down_rect) && let Some(before) = down {
                out = Some(ListOp::MoveFolder { folder: id, before });
            }
        } else if resp.double_clicked() && let Some(id) = folder {
            self.folder_edit = Some((id, name.to_string()));
        } else if resp.clicked() {
            out = Some(ListOp::Toggle(folder));
        }
        let resp = if folder.is_some() {
            resp.on_hover_text(tr!("Klick: auf-/zuklappen · Doppelklick: umbenennen · ▲▼ oder ziehen: Reihenfolge"))
        } else {
            resp
        };
        if let Some(id) = folder {
            resp.context_menu(|ui| {
                if ui.add_enabled(up.is_some(), egui::Button::new(tr!("↑ Nach oben"))).clicked() {
                    out = Some(ListOp::MoveFolder { folder: id, before: up });
                    ui.close();
                }
                if ui.add_enabled(down.is_some(), egui::Button::new(tr!("↓ Nach unten"))).clicked() {
                    out = Some(ListOp::MoveFolder { folder: id, before: down.flatten() });
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Umbenennen")).clicked() {
                    self.folder_edit = Some((id, name.to_string()));
                    ui.close();
                }
                if ui.button(RichText::new(tr!("Ordner löschen")).color(st::REJECT)).on_hover_text(tr!("Die Personen bleiben erhalten und stehen dann unter „Ohne Ordner“")).clicked() {
                    out = Some(ListOp::Delete(id));
                    ui.close();
                }
            });
        }
        out
    }

    /// Eine Person in der Liste; ziehbar, nimmt gezogene Personen an (davor/danach einfügen).
    fn person_row(&mut self, ui: &mut egui::Ui, p: &Person, folder: Option<i64>, next: Option<i64>) -> Option<ListOp> {
        let row_h = 52.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click_and_drag());
        let sel = self.sel_person == Some(p.id);
        if sel && std::mem::take(&mut self.scroll_to_person) {
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
        }
        let painter = ui.painter_at(rect);
        let dragging_me = egui::DragAndDrop::payload::<DragPerson>(ui.ctx()).is_some_and(|d| d.0 == p.id);
        if sel {
            painter.rect_filled(rect.shrink(1.0), radius::MEDIUM, st::accent_alpha(30));
        } else if resp.hovered() && !dragging_me {
            painter.rect_filled(rect.shrink(1.0), radius::MEDIUM, st::SURFACE);
        }
        let img = Rect::from_min_size(rect.min + Vec2::new(4.0, 4.0), Vec2::splat(row_h - 8.0));
        let tex = p.cover.as_ref().and_then(|f| self.thumb(f));
        draw_face(ui, img, tex.as_ref(), false, false, p.ignored || dragging_me);
        let x = img.right() + space::S;
        painter.text(egui::pos2(x, rect.top() + 16.0), Align2::LEFT_CENTER, &p.name, st::semibold(font::BODY), if p.ignored { st::FAINT } else { st::TEXT });
        let mut sub = trn!(p.faces, "{n} Foto", "{n} Fotos");
        if p.suggested > 0 && !p.ignored {
            sub.push_str(" · ");
            sub.push_str(&trn!(p.suggested, "{n} Vorschlag", "{n} Vorschläge"));
        }
        if p.ignored {
            sub.push_str(" · ");
            sub.push_str(tr!("ausgeblendet"));
        }
        painter.text(egui::pos2(x, rect.top() + 35.0), Align2::LEFT_CENTER, sub, FontId::proportional(font::CAPTION), st::MUTED);

        if resp.drag_started() {
            resp.dnd_set_drag_payload(DragPerson(p.id));
        }
        // Ablegen: obere Hälfte = davor, untere = danach
        let upper = ui.ctx().pointer_latest_pos().is_some_and(|q| q.y < rect.center().y);
        if resp.dnd_hover_payload::<DragPerson>().is_some_and(|d| d.0 != p.id) {
            let y = if upper { rect.top() } else { rect.bottom() };
            painter.hline(rect.x_range(), y, Stroke::new(2.0, st::ACCENT));
        }
        if let Some(d) = resp.dnd_release_payload::<DragPerson>() {
            if d.0 == p.id {
                return None;
            }
            let before = if upper { Some(p.id) } else { next.filter(|&n| n != d.0) };
            return Some(ListOp::MovePerson { person: d.0, folder, before });
        }
        let mut out = resp.clicked().then_some(ListOp::Select(p.id));
        let folders = self.folders.clone();
        resp.on_hover_text(tr!("Ziehen: umsortieren oder auf einen Ordner legen")).context_menu(|ui| {
            ui.label(RichText::new(tr!("In Ordner verschieben")).color(st::MUTED));
            for f in &folders {
                if ui.add_enabled(folder != Some(f.id), egui::Button::new(format!("📁 {}", f.name))).clicked() {
                    out = Some(ListOp::MovePerson { person: p.id, folder: Some(f.id), before: None });
                    ui.close();
                }
            }
            if ui.add_enabled(folder.is_some(), egui::Button::new(tr!("Ohne Ordner"))).clicked() {
                out = Some(ListOp::MovePerson { person: p.id, folder: None, before: None });
                ui.close();
            }
            if folders.is_empty() {
                ui.label(RichText::new(tr!("Noch keine Ordner – oben „+ Ordner“")).color(st::FAINT));
            }
        });
        out
    }

    fn ui_person_detail(&mut self, ui: &mut egui::Ui, p: &Person, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            let (img, _) = ui.allocate_exact_size(Vec2::splat(96.0), Sense::hover());
            let tex = p.cover.as_ref().and_then(|f| self.thumb(f));
            draw_face(ui, img, tex.as_ref(), false, false, false);
            ui.add_space(space::M);
            ui.vertical(|ui| {
                ui.label(RichText::new(&p.name).font(st::semibold(font::TITLE + 4.0)).color(st::TEXT));
                ui.label(RichText::new(format!("{} · {}", trn!(p.faces, "{n} Foto bestätigt", "{n} Fotos bestätigt"), trn!(p.suggested, "{n} Vorschlag", "{n} Vorschläge"))).color(st::MUTED));
                ui.add_space(space::S);
                ui.horizontal(|ui| {
                    if ui.button(tr!("Alle Fotos in fotoLib zeigen")).on_hover_text(tr!("Öffnet die Fotos dieser Person im Hauptfenster")).clicked() {
                        actions.push(Action::ShowPerson(p.id));
                    }
                    if ui.add_enabled(p.suggested > 0, egui::Button::new(tr!("Vorschläge prüfen ({n})", n = p.suggested))).clicked() {
                        self.sug_person = Some(p.id);
                        self.tab = Tab::Suggestions;
                        self.cursor = 0;
                        self.reload_suggestions();
                    }
                    if p.cover_set.is_some() && ui.button(tr!("Bild automatisch")).on_hover_text(tr!("Personenbild wieder automatisch wählen (größtes Gesicht)")).clicked() {
                        self.set_cover(p.id, None);
                    }
                    let label = if p.ignored { tr!("Wieder einblenden") } else { tr!("Ausblenden") };
                    if ui.button(label).on_hover_text(tr!("Ausgeblendete Personen bekommen keine Vorschläge und stehen nicht in der Liste")).clicked() {
                        self.set_ignored(p.id, !p.ignored);
                    }
                });
            });
        });
        ui.add_space(space::M);
        egui::Grid::new("person-fields").num_columns(3).spacing([space::S, space::S]).show(ui, |ui| {
            ui.label(RichText::new(tr!("Name")).color(st::MUTED));
            let r = ui.add(fotocore::ui_kit::text_field(&mut self.rename).desired_width(320.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let changed = self.rename.trim() != p.name && !self.rename.trim().is_empty();
            if ui.add_enabled(changed, egui::Button::new(tr!("Umbenennen"))).clicked() || (enter && changed) {
                self.rename_person(p.id);
            }
            ui.end_row();
            ui.label(RichText::new(tr!("Stichwörter")).color(st::MUTED));
            let r = ui.add(fotocore::ui_kit::text_field(&mut self.keywords).hint_text(tr!("z. B. Familie, Schule")).desired_width(320.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let changed = faces::split_keywords(&self.keywords) != p.keywords;
            if ui.add_enabled(changed, egui::Button::new(tr!("Speichern"))).on_hover_text(tr!("Werden zusätzlich zum Namen in alle Fotos der Person geschrieben")).clicked() || (enter && changed) {
                self.save_keywords(p.id);
            }
            ui.end_row();
            ui.label(RichText::new(tr!("Zusammenführen")).color(st::MUTED));
            self.merge_picker(ui, p.id);
            if ui
                .add_enabled(self.merge_into.is_some(), egui::Button::new(tr!("Zusammenführen")))
                .on_hover_text(tr!("„{name}“ in die gewählte Person übernehmen (Gesichter und Stichwörter); „{name}“ verschwindet", name = &p.name))
                .clicked()
                && let Some(into) = self.merge_into
            {
                self.merge(p.id, into);
            }
            ui.end_row();
        });
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            if self.confirm_delete {
                ui.label(RichText::new(tr!("„{name}“ wirklich löschen? Die Gesichter werden wieder unbekannt.", name = &p.name)).color(st::REJECT));
                if ui.button(tr!("Ja, löschen")).clicked() {
                    self.delete_person(p.id);
                }
                if ui.button(tr!("Abbrechen")).clicked() {
                    self.confirm_delete = false;
                }
            } else if ui.button(tr!("Person löschen …")).clicked() {
                self.confirm_delete = true;
            }
            if !self.selected.is_empty() {
                ui.separator();
                let ids: Vec<i64> = self.person_faces.iter().filter(|f| self.selected.contains(&f.id)).map(|f| f.id).collect();
                if ui.button(tr!("{n} ausgewählte: nicht {name}", n = ids.len(), name = &p.name)).on_hover_text(tr!("Zuordnung aufheben (Entf)")).clicked() {
                    self.unassign(&ids);
                }
            }
        });
        ui.add_space(space::S);
        ui.separator();
        // Tastatur: Entf hebt Zuordnung der Auswahl auf
        if !self.selected.is_empty() && ui.memory(|m| m.focused().is_none()) && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            let ids: Vec<i64> = self.selected.iter().copied().collect();
            self.unassign(&ids);
        }
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::selectable(self.best_of, tr!("★ Best of")))
                .on_hover_text(tr!("Zeitleiste: je Monat das beste Foto der Person – Pick und Sterne zuerst, dann Bildqualität, Gesichtsgröße und frontale Haltung; abgelehnte und zum Löschen vorgemerkte nur, wenn es nichts anderes gibt"))
                .clicked()
            {
                self.best_of = !self.best_of;
                self.selected.clear();
                self.reload_person_faces();
            }
            ui.add_space(space::S);
            if self.best_of {
                ui.label(RichText::new(tr!("{n} Monate – Doppelklick öffnet das Foto", n = self.best.len())).color(st::FAINT).size(font::CAPTION));
                return;
            }
            ui.label(RichText::new(tr!("Sortieren")).color(st::MUTED));
            let before = self.person_order;
            egui::ComboBox::from_id_salt("person-order").selected_text(order_label(self.person_order)).show_ui(ui, |ui| {
                for o in [faces::PersonOrder::Newest, faces::PersonOrder::Oldest, faces::PersonOrder::Folder] {
                    ui.selectable_value(&mut self.person_order, o, order_label(o));
                }
            })
            .response
            .on_hover_text(tr!("Reihenfolge der Fotos nach Aufnahmedatum (EXIF, sonst Dateidatum) oder nach Ordner"));
            if self.person_order != before {
                self.reload_person_faces();
            }
            ui.add_space(space::M);
            ui.label(RichText::new(tr!("Rechtsklick auf ein Gesicht: als Personenbild verwenden, anderer Person zuordnen …")).color(st::FAINT).size(font::CAPTION));
        });
        ui.add_space(space::XS);
        let faces = self.person_faces.clone();
        let name = p.name.clone();
        let pid = p.id;
        let cover = p.cover.as_ref().map(|c| c.id);
        if self.best_of {
            self.best_timeline(ui, pid, cover, actions);
            return;
        }
        self.face_grid(ui, "person-faces", &faces, CELL, actions, |this, ui, f| {
            let ids = this.menu_targets(f);
            if ids.len() == 1 {
                let t = if cover == Some(f.id) { tr!("✓ Personenbild") } else { tr!("Als Personenbild verwenden") };
                if ui.add_enabled(cover != Some(f.id), egui::Button::new(t)).clicked() {
                    this.set_cover(pid, Some(f.id));
                    ui.close();
                    return;
                }
            }
            if ui.button(tr!("Nicht {name}", name = &name)).on_hover_text(tr!("Zuordnung aufheben; wird für diese Gesichter nicht mehr vorgeschlagen")).clicked() {
                this.unassign(&ids);
                ui.close();
                return;
            }
            ui.separator();
            this.assign_menu(ui, f);
        });
    }

    /// „Best of“ als Zeitleiste: je Jahr eine Zeile mit zwölf Monatsfeldern, darin das beste
    /// Foto des Monats ([`faces::best_per_month`]); Monate ohne Foto bleiben als leeres Feld
    /// stehen, damit die Spalten über die Jahre zusammenpassen.
    fn best_timeline(&mut self, ui: &mut egui::Ui, pid: i64, cover: Option<i64>, actions: &mut Vec<Action>) {
        if self.best.is_empty() {
            ui.label(RichText::new(tr!("Keine Fotos mit Aufnahmedatum")).color(st::MUTED));
            return;
        }
        let gap = space::S;
        let year_w = 52.0;
        let cell = ((ui.available_width() - year_w - 12.0 * gap - 16.0) / 12.0).clamp(56.0, CELL * 1.4);
        let best = self.best.clone();
        let mut years: Vec<&str> = best.iter().filter_map(|b| b.month.get(..4)).collect();
        years.dedup();
        egui::ScrollArea::vertical().id_salt("person-best").auto_shrink([false, false]).show_rows(ui, cell + gap, years.len(), |ui, range| {
            for year in &years[range] {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let (yr, _) = ui.allocate_exact_size(Vec2::new(year_w, cell), Sense::hover());
                    ui.painter().text(yr.left_center(), Align2::LEFT_CENTER, *year, st::semibold(font::BODY + 2.0), st::TEXT);
                    for m in 1..=12u32 {
                        let key = format!("{year}-{m:02}");
                        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
                        let Some(b) = best.iter().find(|b| b.month == key) else {
                            // leerer Monat: nur das Monatskürzel; Klick zeigt alle Fotos des Monats
                            let p = ui.painter_at(rect);
                            let hot = resp.hovered();
                            if hot {
                                p.rect_filled(rect.shrink(1.0), radius::MEDIUM, st::SURFACE_HOVER);
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            p.rect_stroke(rect.shrink(1.0), radius::MEDIUM, Stroke::new(1.0, if hot { st::MUTED } else { st::FAINT.gamma_multiply(0.4) }), StrokeKind::Inside);
                            p.text(rect.center(), Align2::CENTER_CENTER, month_short(m), FontId::proportional(font::SMALL), if hot { st::TEXT } else { st::FAINT });
                            if resp
                                .on_hover_text(tr!("{month} {year}: kein Foto dieser Person\nKlick zeigt alle Fotos aus diesem Monat", month = month_short(m), year = *year))
                                .clicked()
                            {
                                actions.push(Action::ShowMonth(key));
                            }
                            continue;
                        };
                        let f = &b.face;
                        let tex = self.thumb(f);
                        draw_face(ui, rect, tex.as_ref(), false, self.selected.contains(&f.id), false);
                        let p = ui.painter_at(rect);
                        st::chip(&p, rect.left_bottom() + Vec2::new(3.0, -3.0), Align2::LEFT_BOTTOM, month_short(m), st::TEXT, FontId::proportional(font::CAPTION));
                        let file = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let resp = resp.on_hover_text(trn!(
                            b.photos,
                            "{month} {year}: einziges Foto\n{file}\naufgenommen {date}",
                            "{month} {year}: bestes von {n} Fotos\n{file}\naufgenommen {date}",
                            month = month_short(m),
                            year = *year,
                            file,
                            date = day_label(&b.taken)
                        ));
                        if resp.double_clicked() {
                            actions.push(Action::OpenPhoto(f.path.clone()));
                        } else if resp.clicked() {
                            self.selected.clear();
                            self.selected.insert(f.id);
                        }
                        let fid = f.id;
                        resp.context_menu(|ui| {
                            let t = if cover == Some(fid) { tr!("✓ Personenbild") } else { tr!("Als Personenbild verwenden") };
                            if ui.add_enabled(cover != Some(fid), egui::Button::new(t)).clicked() {
                                self.set_cover(pid, Some(fid));
                                ui.close();
                            }
                            if ui.button(tr!("Foto öffnen")).clicked() {
                                actions.push(Action::OpenPhoto(b.face.path.clone()));
                                ui.close();
                            }
                            if ui.button(tr!("Alle Fotos aus diesem Monat")).on_hover_text(tr!("Galerie mit allen Fotos dieses Monats, nicht nur denen der Person")).clicked() {
                                actions.push(Action::ShowMonth(key.clone()));
                                ui.close();
                            }
                        });
                    }
                });
                ui.add_space(gap - ui.spacing().item_spacing.y);
            }
        });
    }

    /// Einfaches Gitter mit Auswahl (Klick, Strg+Klick), Doppelklick öffnet das Foto.
    fn face_grid(&mut self, ui: &mut egui::Ui, id: &str, list: &[Face], cell: f32, actions: &mut Vec<Action>, menu: impl Fn(&mut FacesUi, &mut egui::Ui, &Face)) {
        if list.is_empty() {
            return;
        }
        let gap = space::S;
        let cols = (((ui.available_width() + gap) / (cell + gap)).floor() as usize).max(1);
        let rows = list.len().div_ceil(cols);
        egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show_rows(ui, cell + gap, rows, |ui, range| {
            for r in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (idx, f) in list.iter().enumerate().skip(r * cols).take(cols) {
                        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
                        let tex = self.thumb(f);
                        draw_face(ui, rect, tex.as_ref(), false, self.selected.contains(&f.id), false);
                        let file = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        // Prüfansicht „Ausgeblendete“: Größe und Sicherheit je Gesicht, rot was unter der Grenze liegt
                        let resp = match self.accept_preview.as_ref().map(|(a, _)| *a) {
                            Some(a) => {
                                let size = f.bx.w.max(f.bx.h);
                                let (small, unsure) = (size < a.min_size, f.score < a.min_score);
                                let p = ui.painter_at(rect);
                                let font = FontId::proportional(font::CAPTION);
                                let col = |bad: bool| if bad { st::REJECT } else { st::TEXT };
                                st::chip(&p, rect.left_bottom() + Vec2::new(3.0, -3.0), Align2::LEFT_BOTTOM, &format!("{:.1} %", size * 100.0), col(small), font.clone());
                                st::chip(&p, rect.right_bottom() + Vec2::new(-3.0, -3.0), Align2::RIGHT_BOTTOM, &format!("{:.0} %", f.score * 100.0), col(unsure), font);
                                resp.on_hover_text(tr!(
                                    "{file}\nGröße {size} % (Grenze {min_size} %){s1}\nSicherheit {score} % (Grenze {min_score} %){s2}",
                                    file,
                                    size = format!("{:.1}", size * 100.0),
                                    min_size = format!("{:.1}", a.min_size * 100.0),
                                    s1 = if small { tr!(" – zu klein") } else { "" },
                                    score = format!("{:.0}", f.score * 100.0),
                                    min_score = format!("{:.0}", (a.min_score * 100.0).max(70.0)),
                                    s2 = if unsure { tr!(" – zu unsicher") } else { "" }
                                ))
                            }
                            // Fotos einer Person: Aufnahmemonat als Chip (beim Sortieren nach Datum) und im Tooltip
                            None => match self.person_dates.get(&f.id).filter(|_| id == "person-faces") {
                                Some(d) => {
                                    if self.person_order != faces::PersonOrder::Folder {
                                        let p = ui.painter_at(rect);
                                        st::chip(&p, rect.left_bottom() + Vec2::new(3.0, -3.0), Align2::LEFT_BOTTOM, &month_label(d), st::TEXT, FontId::proportional(font::CAPTION));
                                    }
                                    resp.on_hover_text(tr!("{file}\naufgenommen {date}", file, date = day_label(d)))
                                }
                                None => resp.on_hover_text(file),
                            },
                        };
                        if resp.double_clicked() {
                            actions.push(Action::OpenPhoto(f.path.clone()));
                        } else if resp.clicked() {
                            let (ctrl, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                            if shift && let Some(a) = self.anchor.filter(|a| *a < list.len()) {
                                if !ctrl {
                                    self.selected.clear();
                                }
                                self.selected.extend(list[a.min(idx)..=a.max(idx)].iter().map(|f| f.id));
                            } else if ctrl {
                                if !self.selected.remove(&f.id) {
                                    self.selected.insert(f.id);
                                }
                                self.anchor = Some(idx);
                            } else if self.selected.len() == 1 && self.selected.contains(&f.id) {
                                self.selected.clear();
                            } else {
                                self.selected.clear();
                                self.selected.insert(f.id);
                                self.anchor = Some(idx);
                            }
                        }
                        self.on_secondary(f, &resp);
                        resp.context_menu(|ui| menu(self, ui, f));
                    }
                });
                ui.add_space(gap - ui.spacing().item_spacing.y);
            }
        });
        if let Some(p) = self.pending_open_take() {
            actions.push(Action::OpenPhoto(p));
        }
    }

    // ----- Vorschläge ------------------------------------------------------

    fn ui_suggestions(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        egui::Panel::left("faces-sug-list")
            .default_size(240.0)
            .size_range(160.0..=700.0)
            .frame(egui::Frame::new().fill(st::PANEL).inner_margin(egui::Margin::same(space::S as i8)))
            .show(ui, |ui| {
                let total: i64 = self.persons.iter().filter(|p| !p.ignored).map(|p| p.suggested).sum();
                let mut choose: Option<Option<i64>> = None;
                if source_row(ui, self.sug_person.is_none(), tr!("Alle Personen"), total).clicked() {
                    choose = Some(None);
                }
                ui.add_space(space::XS);
                egui::ScrollArea::vertical().id_salt("sug-persons").auto_shrink([false, false]).show(ui, |ui| {
                    // meiste Vorschläge zuerst, bei Gleichstand nach Name
                    let mut list: Vec<&Person> = self.persons.iter().filter(|p| !p.ignored && p.suggested > 0).collect();
                    list.sort_by(|a, b| b.suggested.cmp(&a.suggested).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
                    for p in list {
                        let label = self.labels.get(&p.id).unwrap_or(&p.name);
                        if source_row(ui, self.sug_person == Some(p.id), label, p.suggested).clicked() {
                            choose = Some(Some(p.id));
                        }
                    }
                });
                if let Some(c) = choose {
                    self.sug_person = c;
                    if let Some(id) = c {
                        self.select_person(id);
                    }
                    self.cursor = 0;
                    self.selected.clear();
                    self.anchor = None;
                    self.reload_suggestions();
                }
            });
        egui::Panel::right("faces-sug-selection")
            .default_size(300.0)
            .size_range(200.0..=800.0)
            .frame(egui::Frame::new().fill(st::PANEL).inner_margin(egui::Margin::same(space::M as i8)))
            .show(ui, |ui| self.ui_suggestion_panel(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(st::CANVAS).inner_margin(egui::Margin::same(space::M as i8))).show(ui, |ui| {
            self.suggestion_keys(ui, actions);
            let title = match self.sug_person.and_then(|id| self.label(id)) {
                Some(n) => tr!("Ist das {name}?", name = n),
                None => tr!("Vorschläge").to_string(),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).font(st::semibold(font::TITLE)).color(st::TEXT));
                ui.label(RichText::new(trn!(self.suggestions.len(), "{n} Gesicht", "{n} Gesichter")).color(st::MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let all: Vec<i64> = self.suggestions.iter().map(|f| f.id).collect();
                    if ui.add_enabled(!all.is_empty(), egui::Button::new(tr!("Alle ablehnen"))).clicked() {
                        self.reject(&all);
                    }
                    if ui.add_enabled(!all.is_empty(), egui::Button::new(RichText::new(tr!("Alle übernehmen")).color(st::PICK))).clicked() {
                        self.accept(&all);
                    }
                    // Sichere Vorschläge (ab Schwelle) auf einmal übernehmen
                    let thr = self.sure_threshold;
                    let sure: Vec<i64> = self.suggestions.iter().filter(|f| f.suggested_score.is_some_and(|s| s >= thr - 1e-4)).map(|f| f.id).collect();
                    let b = ui
                        .add_enabled(!sure.is_empty(), egui::Button::new(RichText::new(tr!("✓ Sichere übernehmen ({n})", n = sure.len())).color(st::PICK)))
                        .on_hover_text(format!(
                            "{}\n{}",
                            tr!("Alle Vorschläge ab {pct} % Ähnlichkeit übernehmen.", pct = format!("{:.0}", thr * 100.0)),
                            sure_precision_text(thr)
                        ));
                    if b.clicked() {
                        self.accept(&sure);
                    }
                    egui::ComboBox::from_id_salt("sure-threshold")
                        .width(70.0)
                        .selected_text(tr!("ab {pct} %", pct = format!("{:.0}", thr * 100.0)))
                        .show_ui(ui, |ui| {
                            for t in SURE_CHOICES {
                                ui.selectable_value(&mut self.sure_threshold, t, tr!("ab {pct} %", pct = format!("{:.0}", t * 100.0))).on_hover_text(sure_precision_text(t));
                            }
                        })
                        .response
                        .on_hover_text(tr!("Schwelle für „Sichere übernehmen“"));
                    if ui.button(tr!("Aktualisieren")).on_hover_text(tr!("Vorschläge neu berechnen")).clicked()
                        && let Some(w) = &mut self.worker
                    {
                        w.send(Job::Refresh);
                    }
                });
            });
            ui.label(
                RichText::new(tr!("Klick wählt · Strg+Klick fügt hinzu · Umschalt+Klick oder Umschalt+Pfeil Bereich · Strg+Pfeil nur Cursor · Strg+A alle · Esc keine · P/A/Enter übernehmen · X/Entf ablehnen · I ignorieren · O Foto zeigen · S oder Rechtsklick: andere Person"))
                    .color(st::FAINT)
                    .size(font::CAPTION),
            );
            ui.add_space(space::S);
            if self.suggestions.is_empty() {
                hint(ui, tr!("Keine offenen Vorschläge"), tr!("Neue Vorschläge entstehen, wenn Personen benannt oder neue Fotos untersucht werden."));
                return;
            }
            self.suggestion_grid(ui, actions);
            self.assign_popup_ui(ui.ctx());
        });
    }

    /// Fenster „Andere Person“ öffnen: Namensfeld hat gleich den Fokus.
    fn open_assign_popup(&mut self, ids: Vec<i64>) {
        self.menu_text.clear();
        self.menu_focus = true;
        self.assign_popup = Some(ids);
    }

    /// Fenster „Andere Person“ neben dem umrandeten Vorschlag: tippen filtert, Pfeiltasten wählen,
    /// Enter ordnet zu, Esc oder Klick daneben schließt.
    fn assign_popup_ui(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.assign_popup.clone() else { return };
        let screen = ctx.content_rect();
        let pos = self.cursor_rect.map(|r| r.right_top() + Vec2::new(space::S, 0.0)).unwrap_or(screen.center());
        let mut done = false;
        let area = egui::Area::new(egui::Id::unique("faces-assign-popup")).order(egui::Order::Foreground).fixed_pos(pos).constrain(true).show(ctx, |ui| {
            egui::Frame::menu(ui.style()).show(ui, |ui| {
                ui.set_min_width(280.0);
                let n = ids.len();
                ui.label(RichText::new(if n == 1 { tr!("Andere Person zuordnen").to_string() } else { tr!("{n} Gesichter einer anderen Person zuordnen", n) }).strong());
                ui.label(RichText::new(tr!("Tippen filtert · ↑/↓ wählt · Enter ordnet zu · Esc schließt")).color(st::FAINT).size(font::CAPTION));
                ui.add_space(space::XS);
                if let Some(p) = self.person_picker(ui, true, &ids, 8) {
                    self.assign_to(&ids, p);
                    done = true;
                }
            });
        });
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
        if done || outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.assign_popup = None;
            self.menu_text.clear();
        }
    }

    fn suggestion_keys(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if ui.memory(|m| m.focused().is_some()) || self.suggestions.is_empty() || self.assign_popup.is_some() {
            return;
        }
        // S („Suggestion“ für jemand anderen): Fenster „Andere Person“
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::S)) {
            let t = if self.selected.is_empty() {
                self.suggestions.get(self.cursor).map(|f| vec![f.id]).unwrap_or_default()
            } else {
                self.selected.iter().copied().collect()
            };
            if !t.is_empty() {
                self.open_assign_popup(t);
            }
            return;
        }
        let n = self.suggestions.len();
        let cols = self.grid_cols.max(1);
        // Umschalt+Pfeil markiert von der Ankerkachel bis zur neuen Position (wie in der Galerie),
        // Strg+Pfeil bewegt nur den Cursor und lässt die Markierung stehen. Vor den Pfeilen ohne
        // Modifier abfragen: `consume_key(NONE, …)` passt in egui auch bei gedrückter Umschalttaste.
        // je Taste zählen (egui entfernt alle gleichen Ereignisse eines Frames auf einmal), damit
        // schnelles Tippen keinen Schritt verliert
        let arrows = |i: &mut egui::InputState, m: Modifiers| -> Vec<Step> {
            [(Key::ArrowLeft, Step::Left), (Key::ArrowRight, Step::Right), (Key::ArrowUp, Step::Up), (Key::ArrowDown, Step::Down)]
                .into_iter()
                .flat_map(|(k, d)| std::iter::repeat_n(d, i.count_and_consume_key(m, k)))
                .collect()
        };
        let (shift_steps, ctrl_steps) = ui.input_mut(|i| (arrows(i, Modifiers::SHIFT), arrows(i, Modifiers::COMMAND)));
        if !shift_steps.is_empty() {
            let from = self.anchor.filter(|a| *a < n).unwrap_or(self.cursor);
            for d in shift_steps {
                self.cursor = step(self.cursor, n, cols, d);
            }
            self.anchor = Some(from);
            self.selected = self.suggestions[from.min(self.cursor)..=from.max(self.cursor)].iter().map(|f| f.id).collect();
            self.scroll_to_cursor = true;
            return;
        }
        if !ctrl_steps.is_empty() {
            for d in ctrl_steps {
                self.cursor = step(self.cursor, n, cols, d);
            }
            self.scroll_to_cursor = true;
            return;
        }
        let mut moved = None;
        let (left, right, up, down, space_k, accept, reject, ignore, open, all, esc) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Space),
                i.consume_key(Modifiers::NONE, Key::A) | i.consume_key(Modifiers::NONE, Key::P) | i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::X) | i.consume_key(Modifiers::NONE, Key::Delete),
                i.consume_key(Modifiers::NONE, Key::I),
                i.consume_key(Modifiers::NONE, Key::O),
                i.consume_key(Modifiers::COMMAND, Key::A),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        for (pressed, d) in [(left, Step::Left), (right, Step::Right), (up, Step::Up), (down, Step::Down)] {
            if pressed {
                moved = Some(step(self.cursor, n, cols, d));
            }
        }
        if let Some(m) = moved {
            self.cursor = m;
            self.anchor = Some(m);
            self.scroll_to_cursor = true;
        }
        if space_k
            && let Some(f) = self.suggestions.get(self.cursor)
        {
            let id = f.id;
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
            self.cursor = (self.cursor + 1).min(n - 1);
            self.scroll_to_cursor = true;
        }
        if all {
            self.selected = self.suggestions.iter().map(|f| f.id).collect();
        }
        if esc {
            self.selected.clear();
        }
        let targets = || -> Vec<i64> {
            if self.selected.is_empty() {
                self.suggestions.get(self.cursor).map(|f| vec![f.id]).unwrap_or_default()
            } else {
                self.selected.iter().copied().collect()
            }
        };
        if accept {
            let t = targets();
            self.accept(&t);
        } else if reject {
            let t = targets();
            self.reject(&t);
        } else if ignore {
            let t = targets();
            self.ignore(&t);
        } else if open && let Some(f) = self.suggestions.get(self.cursor) {
            actions.push(Action::OpenPhoto(f.path.clone()));
        }
    }

    fn suggestion_grid(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let gap = space::S;
        let foot = 30.0;
        let cell = Vec2::new(CELL + 16.0, CELL + 16.0 + foot);
        let cols = (((ui.available_width() + gap) / (cell.x + gap)).floor() as usize).max(1);
        self.grid_cols = cols;
        let rows = self.suggestions.len().div_ceil(cols);
        let mut area = egui::ScrollArea::vertical().id_salt("sug-grid").auto_shrink([false, false]);
        if self.scroll_to_cursor {
            self.scroll_to_cursor = false;
            let row = self.cursor / cols;
            let y = row as f32 * (cell.y + gap);
            let view_h = ui.available_height();
            let cur = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::unique("sug-grid-offset"))).unwrap_or(0.0);
            if y < cur {
                area = area.vertical_scroll_offset(y);
            } else if y + cell.y > cur + view_h {
                area = area.vertical_scroll_offset(y + cell.y - view_h + gap);
            }
        }
        let list = self.suggestions.clone();
        let mut do_accept: Option<Vec<i64>> = None;
        let mut do_reject: Option<Vec<i64>> = None;
        let out = area.show_rows(ui, cell.y + gap, rows, |ui, range| {
            for r in range {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (i, f) in list.iter().enumerate().skip(r * cols).take(cols) {
                        let (rect, resp) = ui.allocate_exact_size(cell, Sense::click());
                        let sel = self.selected.contains(&f.id);
                        let cur = i == self.cursor;
                        let p = ui.painter_at(rect);
                        p.rect_filled(rect, radius::MEDIUM, if sel { st::accent_alpha(36) } else { st::SURFACE });
                        if cur {
                            self.cursor_rect = Some(rect);
                            p.rect_stroke(rect, radius::MEDIUM, Stroke::new(2.0, st::ACCENT), StrokeKind::Inside);
                        } else if sel {
                            p.rect_stroke(rect, radius::MEDIUM, Stroke::new(1.0, st::accent_alpha(140)), StrokeKind::Inside);
                        }
                        let img = Rect::from_min_size(rect.min + Vec2::splat(8.0), Vec2::splat(CELL));
                        let tex = self.thumb(f);
                        draw_face(ui, img, tex.as_ref(), false, false, false);
                        if let Some(s) = f.suggested_score {
                            st::chip(&p, img.right_top() + Vec2::new(-4.0, 4.0), Align2::RIGHT_TOP, &format!("{:.0} %", s * 100.0), st::TEXT, FontId::proportional(font::CAPTION));
                        }
                        if self.sug_person.is_none()
                            && let Some(n) = f.suggested_id.and_then(|id| self.label(id))
                        {
                            st::chip(&p, img.left_bottom() + Vec2::new(4.0, -4.0), Align2::LEFT_BOTTOM, &n, st::TEXT, FontId::proportional(font::CAPTION));
                        }
                        // Ja / Nein
                        let half = (rect.width() - 24.0) / 2.0;
                        let yes = Rect::from_min_size(egui::pos2(rect.left() + 8.0, img.bottom() + 6.0), Vec2::new(half, foot - 8.0));
                        let no = Rect::from_min_size(egui::pos2(yes.right() + 8.0, yes.top()), yes.size());
                        let ry = ui.interact(yes, ui.scope_id().with(("yes", f.id)), Sense::click()).on_hover_text(tr!("Übernehmen (P, A)"));
                        let rn = ui.interact(no, ui.scope_id().with(("no", f.id)), Sense::click()).on_hover_text(tr!("Ablehnen (X)"));
                        p.rect_filled(yes, radius::SMALL, if ry.hovered() { st::PICK.gamma_multiply(0.5) } else { st::SURFACE_HOVER });
                        p.rect_filled(no, radius::SMALL, if rn.hovered() { st::REJECT.gamma_multiply(0.5) } else { st::SURFACE_HOVER });
                        p.text(yes.center(), Align2::CENTER_CENTER, "✔", FontId::proportional(font::BODY), st::PICK);
                        p.text(no.center(), Align2::CENTER_CENTER, "✖", FontId::proportional(font::BODY), st::REJECT);
                        // ✔/✖ per Maus: diese Kachel wird die aktuelle, nach dem Entfernen ist so gleich
                        // die nächste umrandet (wie bei P/X)
                        if ry.clicked() {
                            self.cursor = i;
                            do_accept = Some(vec![f.id]);
                        } else if rn.clicked() {
                            self.cursor = i;
                            do_reject = Some(vec![f.id]);
                        } else if resp.double_clicked() {
                            actions.push(Action::OpenPhoto(f.path.clone()));
                        } else if resp.clicked() {
                            // Ohne bisherigen Ankerpunkt gilt das umrandete Bild als Anfang des Bereichs.
                            let from = self.anchor.unwrap_or(self.cursor);
                            self.cursor = i;
                            let (shift, ctrl) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
                            if shift && from < list.len() {
                                if !ctrl {
                                    self.selected.clear();
                                }
                                self.anchor = Some(from);
                                self.selected.extend(list[from.min(i)..=from.max(i)].iter().map(|f| f.id));
                            } else if ctrl {
                                if !self.selected.remove(&f.id) {
                                    self.selected.insert(f.id);
                                }
                                self.anchor = Some(i);
                            } else if self.selected.len() == 1 && self.selected.contains(&f.id) {
                                self.selected.clear();
                            } else {
                                self.selected.clear();
                                self.selected.insert(f.id);
                                self.anchor = Some(i);
                            }
                        }
                        if resp.secondary_clicked() {
                            self.cursor = i;
                        }
                        self.on_secondary(f, &resp);
                        let resp = resp.on_hover_text(f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                        resp.context_menu(|ui| {
                            let ids = self.menu_targets(f);
                            let n = ids.len();
                            let who = f.suggested_id.and_then(|id| self.label(id)).filter(|_| n == 1).map(|s| format!(" ({s})")).unwrap_or_default();
                            let count = if n > 1 { format!(" – {n}") } else { String::new() };
                            if ui.button(RichText::new(format!("✔ {}{who}{count}", tr!("Übernehmen"))).color(st::PICK)).clicked() {
                                do_accept = Some(ids.clone());
                                ui.close();
                                return;
                            }
                            if ui
                                .button(RichText::new(format!("✖ {}{count}", tr!("Ablehnen"))).color(st::REJECT))
                                .on_hover_text(tr!("Diese Person wird für das Gesicht nicht mehr vorgeschlagen"))
                                .clicked()
                            {
                                do_reject = Some(ids);
                                ui.close();
                                return;
                            }
                            ui.separator();
                            self.assign_menu(ui, f);
                        });
                    }
                });
                ui.add_space(gap - ui.spacing().item_spacing.y);
            }
        });
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("sug-grid-offset"), out.state.clamped_offset().y));
        let advanced = do_accept.is_some() || do_reject.is_some();
        if let Some(ids) = do_accept {
            self.accept(&ids);
        }
        if let Some(ids) = do_reject {
            self.reject(&ids);
        }
        if advanced {
            self.anchor = Some(self.cursor);
            self.scroll_to_cursor = true;
        }
        if let Some(p) = self.pending_open_take() {
            actions.push(Action::OpenPhoto(p));
        }
    }

    /// Seitenleiste für die markierten Vorschläge: gemeinsam übernehmen, ablehnen,
    /// ignorieren oder einer anderen Person zuordnen.
    fn ui_suggestion_panel(&mut self, ui: &mut egui::Ui) {
        let sel: Vec<Face> = self.suggestions.iter().filter(|f| self.selected.contains(&f.id)).cloned().collect();
        let ids: Vec<i64> = sel.iter().map(|f| f.id).collect();
        ui.label(RichText::new(tr!("Auswahl")).font(st::semibold(font::TITLE)).color(st::TEXT));
        ui.add_space(space::XS);
        // Foto zum umrandeten Vorschlag (bzw. zum zuletzt markierten, wenn der umrandete nicht dazugehört)
        let cur = self.suggestions.get(self.cursor).cloned();
        let shown = match &cur {
            Some(f) if sel.is_empty() || self.selected.contains(&f.id) => Some(f.clone()),
            _ => sel.last().cloned(),
        };
        if ids.is_empty() {
            if let Some(f) = &shown {
                let who = f.suggested_id.and_then(|id| self.label(id)).unwrap_or_else(|| "?".into());
                ui.label(RichText::new(tr!("Aktueller Vorschlag: {who}", who)).color(st::MUTED));
                ui.add_space(space::XS);
                self.photo_preview(ui, f);
                ui.add_space(space::S);
            }
            ui.label(
                RichText::new(tr!("Vorschläge markieren (Klick, Strg+Klick, Umschalt+Klick, Umschalt+Pfeil, Strg+A), dann hier oder mit P/A, X und S gemeinsam übernehmen, ablehnen oder einer anderen Person zuordnen."))
                    .color(st::FAINT),
            );
            return;
        }
        ui.label(RichText::new(trn!(ids.len(), "{n} Vorschlag ausgewählt", "{n} Vorschläge ausgewählt")).color(st::MUTED));
        ui.add_space(space::XS);
        self.selection_preview(ui, &sel);
        if let Some(f) = &shown {
            ui.add_space(space::S);
            self.photo_preview(ui, f);
        }
        // Für wen sind die markierten Vorschläge?
        let mut who: Vec<(String, usize)> = Vec::new();
        for f in &sel {
            let n = f.suggested_id.and_then(|id| self.label(id)).unwrap_or_else(|| "?".into());
            match who.iter_mut().find(|(w, _)| *w == n) {
                Some((_, c)) => *c += 1,
                None => who.push((n, 1)),
            }
        }
        who.sort_by_key(|w| std::cmp::Reverse(w.1));
        let who_text = who.iter().map(|(n, c)| if who.len() == 1 { n.clone() } else { format!("{n} ({c})") }).collect::<Vec<_>>().join(", ");
        ui.add_space(space::S);
        ui.label(RichText::new(tr!("Vorgeschlagen: {who}", who = who_text)).color(st::MUTED));
        ui.add_space(space::XS);
        let w = ui.available_width();
        if ui
            .add(egui::Button::new(RichText::new(tr!("✔ Übernehmen ({n})", n = ids.len())).color(st::PICK).strong()).min_size(Vec2::new(w, 30.0)))
            .on_hover_text(tr!("Jedes Gesicht wird der vorgeschlagenen Person zugeordnet (A)"))
            .clicked()
        {
            self.accept(&ids);
            return;
        }
        if ui
            .add(egui::Button::new(RichText::new(tr!("✖ Ablehnen ({n})", n = ids.len())).color(st::REJECT)).min_size(Vec2::new(w, 30.0)))
            .on_hover_text(tr!("Die vorgeschlagene Person wird für diese Gesichter nicht mehr vorgeschlagen (X)"))
            .clicked()
        {
            self.reject(&ids);
            return;
        }
        if ui
            .add(egui::Button::new(tr!("Ignorieren")).min_size(Vec2::new(w, 26.0)))
            .on_hover_text(tr!("Kein Personenbezug, kommt in keinen Vorschlägen mehr vor (I)"))
            .clicked()
        {
            self.ignore(&ids);
            return;
        }
        ui.add_space(space::M);
        ui.label(RichText::new(tr!("Stattdessen zuordnen zu … (ähnlichste zuerst)")).color(st::MUTED).size(font::CAPTION));
        egui::ScrollArea::vertical().id_salt("sug-assign-picker").max_height((ui.available_height() - 40.0).max(80.0)).show(ui, |ui| {
            if let Some(p) = self.person_picker(ui, false, &ids, 12) {
                self.assign_to(&ids, p);
                self.refresh_soon();
            }
        });
        ui.add_space(space::S);
        if ui.button(tr!("Auswahl aufheben")).clicked() {
            self.selected.clear();
        }
    }

    /// Kleine Vorschaubilder der markierten Gesichter (höchstens zwei Zeilen).
    /// Ausgeblendete Gesichter trotz Grenzen wieder zeigen.
    fn keep(&mut self, ids: &[i64]) {
        let Some(lib) = self.lib() else { return };
        match faces::keep_faces(lib, ids) {
            Ok(_) => {
                if let Some((_, v)) = &mut self.accept_preview {
                    v.retain(|f| !ids.contains(&f.id));
                }
                self.selected.retain(|id| !ids.contains(id));
                self.accept_hidden = None;
                self.changed = true;
                self.request_unknown(false);
                self.set_status(trn!(ids.len(), "{n} Gesicht wird wieder gezeigt", "{n} Gesichter werden wieder gezeigt"), false);
            }
            Err(e) => self.set_status(tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), true),
        }
    }

    /// Angezeigte Liste im Reiter „Unbekannt“: die unbekannten oder (zum Prüfen) die ausgeblendeten.
    fn unknown_list(&self) -> &[Face] {
        match &self.accept_preview {
            Some((_, v)) => v,
            None => &self.unknown,
        }
    }

    /// Die Gesichter zeigen, die `a` ausblenden würde.
    fn show_hidden_preview(&mut self, a: faces::Accept) {
        let v = self.lib.as_ref().and_then(|l| faces::not_accepted_faces(l, &a, HIDDEN_PREVIEW_MAX).map_err(|e| log::warn!("Ausgeblendete Gesichter: {e:#}")).ok()).unwrap_or_default();
        self.selected.clear();
        self.accept_preview = Some((a, v));
    }

    /// Gespeicherte Grenzen (einmal aus der Library gelesen).
    fn accept_saved(&mut self) -> faces::Accept {
        if self.accept_saved.is_none() {
            self.accept_saved = self.lib.as_ref().map(faces::accept);
        }
        self.accept_saved.unwrap_or_default()
    }

    /// Wie viele offene Gesichter die Grenzen `a` ausblenden (zwischengespeichert).
    fn accept_count(&mut self, a: &faces::Accept) -> i64 {
        if let Some((k, n)) = self.accept_hidden
            && k == *a
        {
            return n;
        }
        let n = self.lib.as_ref().and_then(|l| faces::count_not_accepted(l, a).ok()).unwrap_or(0);
        self.accept_hidden = Some((*a, n));
        n
    }

    /// Menü „Was zählt als Gesicht“: Mindestgröße und -sicherheit, Vorschau der Anzahl.
    fn accept_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(380.0);
        let saved = self.accept_saved();
        let mut a = self.accept_edit.unwrap_or(saved);
        ui.label(RichText::new(tr!("Was zählt als Gesicht")).strong());
        ui.label(RichText::new(tr!("Gilt für unbekannte Gesichter und Vorschläge in allen Programmen. Benannte Gesichter bleiben immer.")).color(st::MUTED).size(font::SMALL));
        ui.add_space(space::S);
        egui::Grid::new(ui.scope_id().with("accept")).num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
            ui.label(tr!("Mindestgröße:")).on_hover_text(tr!("Längere Seite des Gesichtsrahmens im Verhältnis zum Bild. Gesichter im Hintergrund sind meist kleiner als 3 %."));
            let mut pct = a.min_size * 100.0;
            ui.horizontal(|ui| {
                if ui.add(egui::Slider::new(&mut pct, 0.0..=10.0).step_by(0.5).suffix(" %")).changed() {
                    a.min_size = pct / 100.0;
                }
                if ui.small_button(tr!("3 % (empfohlen)")).clicked() {
                    a.min_size = faces::Accept::SUGGESTED_SIZE;
                }
            });
            ui.end_row();
            ui.label(tr!("Mindestsicherheit:")).on_hover_text(tr!("Wie sicher die Erkennung ist, dass es ein Gesicht ist. Unter 70 % wird nichts gespeichert."));
            let mut pct = (a.min_score * 100.0).max(70.0);
            if ui.add(egui::Slider::new(&mut pct, 70.0..=99.0).step_by(1.0).suffix(" %")).changed() {
                a.min_score = if pct <= 70.0 { 0.0 } else { pct / 100.0 };
            }
            ui.end_row();
        });
        ui.add_space(space::S);
        let n = self.accept_count(&a);
        ui.label(RichText::new(trn!(n as usize, "{n} offenes Gesicht wird ausgeblendet", "{n} offene Gesichter werden ausgeblendet")).color(if n > 0 { st::WARNING } else { st::MUTED }));
        self.accept_edit = Some(a);
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            if ui.add_enabled(a != saved, egui::Button::new(tr!("Übernehmen"))).clicked() {
                if let Some(lib) = &self.lib {
                    match faces::set_accept(lib, a) {
                        Ok(()) => {
                            self.accept_saved = Some(a);
                            self.accept_preview = None;
                            self.changed = true;
                            self.selected.clear();
                            // Liste und Vorschläge mit den neuen Grenzen neu berechnen
                            self.request_unknown(true);
                            self.set_status(trn!(n as usize, "{n} Gesicht ausgeblendet", "{n} Gesichter ausgeblendet"), false);
                        }
                        Err(e) => self.set_status(tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), true),
                    }
                }
                self.accept_edit = None;
                ui.close();
            }
            if ui.button(tr!("Keine Grenze")).on_hover_text(tr!("Alle erkannten Gesichter zeigen")).clicked() {
                self.accept_edit = Some(faces::Accept::default());
            }
            if ui
                .add_enabled(n > 0, egui::Button::new(tr!("Ausgeblendete ansehen")))
                .on_hover_text(tr!("Die Gesichter zeigen, die mit diesen Grenzen wegfallen – größte zuerst –, um zu prüfen, ob die Einstellung passt. Ändert nichts."))
                .clicked()
            {
                self.show_hidden_preview(a);
                ui.close();
            }
        });
    }

    /// Das ganze Foto mit dem Gesicht eingerahmt (zuletzt markiertes Gesicht). Klick zeigt
    /// das Foto in fotoLib.
    fn photo_preview(&mut self, ui: &mut egui::Ui, f: &Face) {
        let tex = self.thumbs.as_mut().and_then(|t| t.photo(&f.path));
        let w = ui.available_width();
        let aspect = tex.as_ref().map(|t| t.aspect_ratio()).unwrap_or(1.5);
        let h = (w / aspect).min(240.0);
        let size = Vec2::new(h * aspect, h);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        match &tex {
            Some(t) => {
                painter.image(t.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                let b = egui::Rect::from_min_size(
                    rect.min + Vec2::new(f.bx.x * rect.width(), f.bx.y * rect.height()),
                    Vec2::new(f.bx.w * rect.width(), f.bx.h * rect.height()),
                );
                // auch winzige Gesichter sichtbar einrahmen
                let b = egui::Rect::from_center_size(b.center(), b.size().max(Vec2::splat(10.0)));
                painter.rect_stroke(b, 2.0, egui::Stroke::new(2.0, st::ACCENT), egui::StrokeKind::Outside);
            }
            None => {
                painter.rect_filled(rect, 4.0, st::SURFACE);
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, tr!("lädt …"), egui::FontId::proportional(font::SMALL), st::FAINT);
            }
        }
        let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let pct = format!("{:.1}", f.bx.w.max(f.bx.h) * 100.0);
        let resp = resp.on_hover_text(tr!("Klick: Foto in fotoLib zeigen")).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            self.pending_open = Some(f.path.clone());
        }
        ui.label(RichText::new(tr!("{name} · Gesicht {pct} % des Bildes", name, pct)).color(st::FAINT).size(font::CAPTION));
    }

    fn selection_preview(&mut self, ui: &mut egui::Ui, sel: &[Face]) {
        let s = 44.0;
        let per_row = (((ui.available_width() + 4.0) / (s + 4.0)).floor() as usize).max(1);
        let shown: Vec<&Face> = sel.iter().take(per_row * 2).collect();
        for chunk in shown.chunks(per_row) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for f in chunk {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(s), Sense::hover());
                    let tex = self.thumb(f);
                    draw_face(ui, rect, tex.as_ref(), false, false, false);
                }
            });
        }
        if sel.len() > per_row * 2 {
            ui.label(RichText::new(tr!("… und {n} weitere", n = sel.len() - per_row * 2)).color(st::FAINT).size(font::CAPTION));
        }
    }

    // ----- Unbekannt -------------------------------------------------------

    fn ui_unknown(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if self.unknown_stale && self.unknown.is_empty() && !self.unknown_loading {
            self.request_unknown(false);
        }
        egui::Panel::right("faces-unknown-assign")
            .default_size(300.0)
            .size_range(200.0..=800.0)
            .frame(egui::Frame::new().fill(st::PANEL).inner_margin(egui::Margin::same(space::M as i8)))
            .show(ui, |ui| self.ui_assign_panel(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(st::CANVAS).inner_margin(egui::Margin::same(space::M as i8))).show(ui, |ui| {
            if ui.memory(|m| m.focused().is_none()) {
                let (all, esc) = ui.input_mut(|i| (i.consume_key(Modifiers::COMMAND, Key::A), i.consume_key(Modifiers::NONE, Key::Escape)));
                if all {
                    self.selected = self.unknown_list().iter().map(|f| f.id).collect();
                }
                if esc {
                    self.selected.clear();
                }
            }
            ui.horizontal(|ui| {
                if self.accept_preview.is_some() {
                    ui.label(RichText::new(tr!("Ausgeblendete Gesichter")).font(st::semibold(font::TITLE)).color(st::TEXT));
                } else {
                    ui.label(RichText::new(tr!("Unbekannte Gesichter")).font(st::semibold(font::TITLE)).color(st::TEXT));
                    ui.label(RichText::new(tr!("{n} · nach Ähnlichkeit sortiert", n = self.unknown.len())).color(st::MUTED));
                }
                let saved = self.accept_saved();
                let hidden = self.accept_count(&saved);
                let label = if hidden > 0 { tr!("Was zählt als Gesicht · {n} ausgeblendet", n = hidden) } else { tr!("Was zählt als Gesicht …").to_string() };
                ui.menu_button(label, |ui| self.accept_menu(ui)).response.on_hover_text(tr!(
                    "Kleine Gesichter im Hintergrund und unsichere Erkennungen ausblenden – hier und in den Vorschlägen. Nichts wird gelöscht; mit einer kleineren Grenze sind sie wieder da."
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = self.named_since_refresh;
                    let label = if n > 0 { tr!("Vorschläge aktualisieren ({n} neu zugeordnet)", n) } else { tr!("Vorschläge aktualisieren").to_string() };
                    let mut b = egui::Button::new(RichText::new(label).strong());
                    if n > 0 || self.unknown_stale {
                        b = b.fill(st::accent_alpha(70));
                    }
                    let r = ui.add_enabled(!self.unknown_loading, b).on_hover_text(tr!(
                        "Mit den zugeordneten Gesichtern Vorschläge für die übrigen berechnen.\n\
                         Vorgeschlagene Gesichter wandern in den Reiter „Vorschläge“ – dort übernehmen, ablehnen oder ignorieren;\n\
                         das fließt in die nächsten Vorschläge ein. Die Liste hier wird danach neu sortiert."
                    ));
                    if r.clicked() {
                        self.request_unknown(true);
                        self.named_since_refresh = 0;
                    }
                    if self.unknown_loading {
                        ui.label(RichText::new(tr!("wird sortiert …")).color(st::MUTED));
                        ui.add(egui::Spinner::new().size(12.0));
                    }
                });
            });
            ui.label(
                RichText::new(tr!("Klick wählt · Strg+Klick fügt hinzu · Umschalt+Klick wählt einen Bereich · Strg+A alle · Esc keine · Rechtsklick: zuordnen · Doppelklick: Foto zeigen"))
                    .color(st::FAINT)
                    .size(font::CAPTION),
            );
            ui.add_space(space::S);
            if let Some((a, v)) = &self.accept_preview {
                let (a, n) = (*a, v.len());
                let mut back = false;
                egui::Frame::new().fill(st::accent_alpha(30)).corner_radius(radius::MEDIUM).inner_margin(egui::Margin::same(space::S as i8)).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(tr!(
                                "Ausgeblendet bei Mindestgröße {size} % und Mindestsicherheit {score} %: {n} Gesichter, größte zuerst.",
                                size = format!("{:.1}", a.min_size * 100.0),
                                // 0 = keine Grenze: gespeichert wird ohnehin erst ab 70 %
                                score = (a.min_score * 100.0).round().max(70.0) as i64,
                                n = if n >= HIDDEN_PREVIEW_MAX { format!("{n}+") } else { n.to_string() }
                            ))
                            .color(st::TEXT),
                        );
                        ui.label(RichText::new(tr!("Sind wichtige Gesichter dabei, die Grenze senken.")).color(st::MUTED));
                        if ui.button(tr!("Zurück zu „Unbekannt“")).clicked() {
                            back = true;
                        }
                    });
                });
                ui.add_space(space::S);
                if back || ui.input(|i| i.key_pressed(Key::Backspace)) && ui.memory(|m| m.focused().is_none()) {
                    self.accept_preview = None;
                    self.selected.clear();
                    return;
                }
                if n == 0 {
                    hint(ui, tr!("Nichts ausgeblendet"), tr!("Mit diesen Grenzen fallen keine offenen Gesichter weg."));
                    return;
                }
                let list = self.unknown_list().to_vec();
                self.face_grid(ui, "hidden-faces", &list, SMALL_CELL + 12.0, actions, |this, ui, f| this.assign_menu(ui, f));
                return;
            }
            if self.unknown.is_empty() {
                if self.unknown_loading {
                    hint(ui, tr!("Gesichter werden sortiert …"), "");
                } else {
                    hint(ui, tr!("Keine unbekannten Gesichter"), tr!("Mit „Gesichter suchen“ oben rechts Fotos untersuchen – oder unter „Vorschläge“ weitermachen."));
                }
                return;
            }
            let list = self.unknown.clone();
            self.face_grid(ui, "unknown-faces", &list, SMALL_CELL + 12.0, actions, |this, ui, f| this.assign_menu(ui, f));
        });
    }

    /// Seitenleiste „Zuordnen“ für die markierten unbekannten Gesichter.
    fn ui_assign_panel(&mut self, ui: &mut egui::Ui) {
        let sel: Vec<Face> = self.unknown_list().iter().filter(|f| self.selected.contains(&f.id)).cloned().collect();
        let ids: Vec<i64> = sel.iter().map(|f| f.id).collect();
        ui.label(RichText::new(tr!("Zuordnen")).font(st::semibold(font::TITLE)).color(st::TEXT));
        ui.add_space(space::XS);
        if ids.is_empty() {
            ui.label(RichText::new(tr!("Gesichter markieren (Klick, Strg+Klick, Umschalt+Klick), dann hier eine Person wählen oder eine neue anlegen.")).color(st::FAINT));
            ui.add_space(space::S);
            ui.label(RichText::new(tr!("Danach „Vorschläge aktualisieren“: ähnliche Gesichter werden den Personen vorgeschlagen.")).color(st::FAINT));
            return;
        }
        ui.label(RichText::new(trn!(ids.len(), "{n} Gesicht ausgewählt", "{n} Gesichter ausgewählt")).color(st::MUTED));
        ui.add_space(space::XS);
        self.selection_preview(ui, &sel);
        ui.add_space(space::S);
        if let Some(f) = sel.last() {
            self.photo_preview(ui, f);
            ui.add_space(space::S);
        }
        ui.label(RichText::new(tr!("Person (ähnlichste zuerst)")).color(st::MUTED).size(font::CAPTION));
        egui::ScrollArea::vertical().id_salt("assign-picker").max_height((ui.available_height() - 48.0).max(80.0)).show(ui, |ui| {
            if let Some(p) = self.person_picker(ui, false, &ids, 14) {
                self.assign_to(&ids, p);
            }
        });
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            if ui.button(tr!("Ignorieren")).on_hover_text(tr!("Kein Personenbezug, kommt in keinen Vorschlägen mehr vor (z. B. Fremde, Fehlerkennungen)")).clicked() {
                self.ignore(&ids);
            }
            if self.accept_preview.is_some() && ui.button(trn!(ids.len(), "Trotzdem zeigen", "{n} trotzdem zeigen")).on_hover_text(keep_hint()).clicked() {
                self.keep(&ids);
            }
            if ui.button(tr!("Auswahl aufheben")).clicked() {
                self.selected.clear();
            }
        });
    }

    // ----- Bildschirmfotos ---------------------------------------------------

    fn run_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 7] = [
            "faces-1-personen",
            "faces-2-vorschlaege",
            "faces-3-unbekannt",
            "faces-4-was-zaehlt",
            "faces-5-ausgeblendet",
            "faces-6-andere-person",
            "faces-7-umschalt-pfeil",
        ];
        // Schritt 4: Menü „Was zählt als Gesicht“ (Inhalt in einem festen Bereich, im Test gibt
        // es keine Maus zum Aufklappen), Mindestgröße als Entwurf auf die Empfehlung gesetzt
        if self.shots.as_ref().is_some_and(|s| s.step == 3) {
            if self.accept_edit.is_none() {
                self.accept_edit = Some(faces::Accept { min_size: faces::Accept::SUGGESTED_SIZE, ..self.accept_saved() });
            }
            egui::Area::new(egui::Id::unique("faces-shot-accept")).fixed_pos(egui::pos2(420.0, 140.0)).show(ctx, |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| self.accept_menu(ui));
            });
        }
        // Schritt 1 (Personen): Feld „Zusammenführen“ mit offener Liste für den Suchtext „a“
        if self.shots.as_ref().is_some_and(|s| s.step == 0 && !s.taken) && self.merge_text.is_empty() {
            self.merge_text = "a".into();
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("merge-picker-open"), true));
        }
        if self.shots.as_ref().is_some_and(|s| s.step == 2 && !s.taken) && self.selected.is_empty() {
            self.selected.extend(self.unknown.iter().take(3).map(|f| f.id));
        }
        let Some(s) = &mut self.shots else { return };
        ctx.request_repaint();
        if !s.taken && s.at.elapsed() > Duration::from_millis(3000) {
            if s.step == 6 {
                let marked = self.suggestions.iter().enumerate().filter(|(_, f)| self.selected.contains(&f.id)).map(|(i, _)| i).collect::<Vec<_>>();
                log::info!("Vorschläge-Prüfung: Cursor {}, markiert {marked:?}", self.cursor);
            }
            let _ = std::fs::create_dir_all(&s.dir);
            if let Some(name) = NAMES.get(s.step) {
                let path = s.dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
            }
            s.taken = true;
        }
        if s.taken && s.at.elapsed() > Duration::from_millis(4000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                1 => {
                    self.tab = Tab::Suggestions;
                    self.reload_suggestions();
                    self.selected.extend(self.suggestions.iter().skip(1).take(2).map(|f| f.id));
                }
                2 => self.tab = Tab::Unknown,
                4 => {
                    let a = faces::Accept { min_size: faces::Accept::SUGGESTED_SIZE, ..self.accept_saved() };
                    self.show_hidden_preview(a);
                    if let Some((_, v)) = &self.accept_preview {
                        self.selected.extend(v.iter().take(1).map(|f| f.id));
                    }
                }
                5 => {
                    // Vorschläge mit offenem Fenster „Andere Person“ (wie nach S), zweite Kachel
                    self.accept_preview = None;
                    self.selected.clear();
                    self.tab = Tab::Suggestions;
                    self.reload_suggestions();
                    self.cursor = 1.min(self.suggestions.len().saturating_sub(1));
                    if let Some(f) = self.suggestions.get(self.cursor) {
                        let ids = vec![f.id];
                        self.open_assign_popup(ids);
                    }
                }
                6 => {
                    // Mehrfachauswahl per Tastatur: erste Kachel, zweimal Umschalt+→ (echte
                    // Tastenereignisse, laufen gleich danach durch suggestion_keys)
                    self.assign_popup = None;
                    ctx.memory_mut(|m| {
                        if let Some(id) = m.focused() {
                            m.surrender_focus(id);
                        }
                    });
                    self.selected.clear();
                    self.cursor = 0;
                    self.anchor = None;
                    for _ in 0..2 {
                        ctx.input_mut(|i| {
                            i.events.push(egui::Event::Key { key: Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::SHIFT })
                        });
                    }
                }
                n if n >= NAMES.len() => ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close),
                _ => {}
            }
        }
    }
}

impl FacesUi {
    // Kontextmenü „Foto zeigen“ merkt sich die Datei bis zum Ende des Gitters
    fn pending_open_take(&mut self) -> Option<PathBuf> {
        self.pending_open.take()
    }
}

/// Gesichtsausschnitt zeichnen.
/// Bezeichnung einer Reihenfolge im Tab „Personen“.
fn order_label(o: faces::PersonOrder) -> &'static str {
    match o {
        faces::PersonOrder::Newest => tr!("Neueste zuerst"),
        faces::PersonOrder::Oldest => tr!("Älteste zuerst"),
        faces::PersonOrder::Folder => tr!("Nach Ordner"),
    }
}

/// Kurzer Monatsname (gleiche Übersetzungen wie die Datumsauswahl).
fn month_short(m: u32) -> &'static str {
    match m {
        1 => tr!("Jan"),
        2 => tr!("Feb"),
        3 => tr!("Mär"),
        4 => tr!("Apr"),
        5 => tr!("Mai"),
        6 => tr!("Jun"),
        7 => tr!("Jul"),
        8 => tr!("Aug"),
        9 => tr!("Sep"),
        10 => tr!("Okt"),
        11 => tr!("Nov"),
        _ => tr!("Dez"),
    }
}

/// „2019-05-01T10:00:00“ → „05.2019“ (kurz genug für den Chip auf der Miniatur).
fn month_label(iso: &str) -> String {
    match (iso.get(0..4), iso.get(5..7)) {
        (Some(y), Some(m)) => format!("{m}.{y}"),
        _ => iso.to_string(),
    }
}

/// „2019-05-01T10:00:00“ → „01.05.2019“.
fn day_label(iso: &str) -> String {
    match (iso.get(0..4), iso.get(5..7), iso.get(8..10)) {
        (Some(y), Some(m), Some(d)) => format!("{d}.{m}.{y}"),
        _ => iso.to_string(),
    }
}

fn draw_face(ui: &egui::Ui, rect: Rect, tex: Option<&TextureHandle>, cursor: bool, selected: bool, dim: bool) {
    let p = ui.painter_at(rect.expand(2.0));
    p.rect_filled(rect, radius::MEDIUM, st::IMAGE_BG);
    match tex {
        Some(t) => {
            let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            p.image(t.id(), rect, uv, if dim { Color32::from_gray(60) } else { Color32::WHITE });
        }
        None => {
            p.circle_filled(rect.center() - Vec2::new(0.0, rect.height() * 0.08), rect.width() * 0.16, st::SURFACE_HOVER);
            p.rect_filled(
                Rect::from_center_size(rect.center() + Vec2::new(0.0, rect.height() * 0.26), Vec2::new(rect.width() * 0.5, rect.height() * 0.22)),
                radius::LARGE,
                st::SURFACE_HOVER,
            );
        }
    }
    if selected {
        p.rect_stroke(rect, radius::MEDIUM, Stroke::new(3.0, st::ACCENT), StrokeKind::Inside);
    } else if cursor {
        p.rect_stroke(rect, radius::MEDIUM, Stroke::new(2.0, st::TEXT), StrokeKind::Inside);
    }
}

fn hint(ui: &mut egui::Ui, title: &str, sub: &str) {
    ui.add_space(space::XXL);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).font(st::semibold(font::TITLE)).color(st::MUTED));
        ui.add_space(space::XS);
        ui.label(RichText::new(sub).color(st::FAINT));
    });
}

fn source_row(ui: &mut egui::Ui, sel: bool, title: &str, count: i64) -> egui::Response {
    let h = 30.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
    let p = ui.painter_at(rect);
    if sel {
        p.rect_filled(rect, radius::MEDIUM, st::accent_alpha(30));
        p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 6.0), Vec2::new(3.0, h - 12.0)), 1.5, st::ACCENT);
    } else if resp.hovered() {
        p.rect_filled(rect, radius::MEDIUM, st::SURFACE);
    }
    p.text(rect.left_center() + Vec2::new(space::M, 0.0), Align2::LEFT_CENTER, title, FontId::proportional(font::BODY), if sel { st::TEXT } else { st::MUTED });
    p.text(rect.right_center() - Vec2::new(space::S, 0.0), Align2::RIGHT_CENTER, count.to_string(), FontId::proportional(font::CAPTION), st::FAINT);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Pfeilrichtung im Kachelraster der Vorschläge.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Left,
    Right,
    Up,
    Down,
}

/// Neue Cursor-Position nach einem Pfeil in einem Raster aus `n` Kacheln mit `cols` Spalten
/// (bleibt am Rand stehen).
fn step(cursor: usize, n: usize, cols: usize, d: Step) -> usize {
    let last = n.saturating_sub(1);
    let cols = cols.max(1);
    match d {
        Step::Left => cursor.saturating_sub(1),
        Step::Right => (cursor + 1).min(last),
        Step::Up => cursor.saturating_sub(cols),
        Step::Down => (cursor + cols).min(last),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_stays_inside_grid() {
        // 7 Kacheln in 3 Spalten: 0 1 2 / 3 4 5 / 6
        assert_eq!(step(0, 7, 3, Step::Left), 0);
        assert_eq!(step(0, 7, 3, Step::Right), 1);
        assert_eq!(step(6, 7, 3, Step::Right), 6);
        assert_eq!(step(4, 7, 3, Step::Up), 1);
        assert_eq!(step(1, 7, 3, Step::Up), 0);
        assert_eq!(step(4, 7, 3, Step::Down), 6, "letzte Zeile ist kürzer");
        assert_eq!(step(0, 1, 0, Step::Down), 0);
        assert_eq!(step(0, 0, 3, Step::Right), 0);
    }
}
