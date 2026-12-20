//! MCP-Server von fotoLib (`http://127.0.0.1:47812/mcp`): die gemeinsamen Library-Werkzeuge
//! plus Steuerung des offenen Fensters (Ansicht, Auswahl, Foto zeigen, Quelle öffnen, Suche
//! setzen, Gesichtersuche). Was das Fenster betrifft, läuft über die [`fotomcp::bridge`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use eframe::egui;
use fotomcp::{arg_bool, arg_i64, arg_str, Server, Tool, UiHandle};
use serde_json::{json, Value};

use super::{App, Filter, Mode};
use crate::db::Source;

/// Anfrage an die Oberfläche.
pub(super) enum UiReq {
    View,
    Selection(usize),
    Show(String),
    Open(Value),
    Search(Value),
    Compare(Value),
    FaceScan(Option<String>),
    FaceStatus,
    Recompute(Value),
}

/// Library über MCP geändert: Oberfläche lädt neu.
static LIB_CHANGED: AtomicBool = AtomicBool::new(false);

pub(super) fn start(ctx: egui::Context) -> fotomcp::UiBridge<UiReq> {
    let c2 = ctx.clone();
    let (h, bridge) = fotomcp::bridge::<UiReq>(move || c2.request_repaint());
    let obj = |p: Value| json!({ "type": "object", "properties": p });
    let ui = |h: &UiHandle<UiReq>, f: fn(&Value) -> UiReq| {
        let h = h.clone();
        move |a: &Value| h.call(f(a))
    };
    let mut tools = vec![
        Tool::new(
            "get_view",
            "Was fotoLib gerade zeigt: Quelle (Ordner/Import/Album/Suche), Ansicht, Anzahl Fotos, aktive Suche, aktuelles Foto mit Bewertung und Stichwörtern, Anzahl ausgewählter.",
            obj(json!({})),
            true,
            ui(&h, |_| UiReq::View),
        ),
        Tool::new(
            "get_selection",
            "Die in fotoLib ausgewählten Fotos (bzw. das aktuelle) mit Details.",
            obj(json!({ "limit": { "type": "integer", "default": 200 } })),
            true,
            ui(&h, |a| UiReq::Selection(arg_i64(a, "limit").unwrap_or(200).clamp(1, 2000) as usize)),
        ),
        Tool::new(
            "show_photo",
            "Ein Foto in fotoLib groß anzeigen (öffnet bei Bedarf seinen Ordner).",
            json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
            false,
            ui(&h, |a| UiReq::Show(arg_str(a, "path").unwrap_or("").to_string())),
        ),
        Tool::new(
            "open_view",
            "In fotoLib eine Quelle öffnen: genau eines von folder (samt Unterordnern), album (Name/ID), import_id, person (Name) oder all=true (ganze Bibliothek).",
            obj(json!({
                "folder": { "type": "string" },
                "album": { "type": ["string", "integer"] },
                "import_id": { "type": "integer" },
                "person": { "type": "string" },
                "all": { "type": "boolean" },
            })),
            false,
            ui(&h, |a| UiReq::Open(a.clone())),
        ),
        Tool::new(
            "set_search",
            "Suche/Filter in fotoLib setzen und anzeigen (gleiche Felder wie search_photos). scope=library sucht in der ganzen Bibliothek, sonst in der aktuellen Quelle. Leere Argumente setzen die Suche zurück.",
            json!({ "type": "object", "properties": {
                "text": { "type": "string" }, "keywords": { "type": "array", "items": { "type": "string" } },
                "persons": { "type": "array", "items": { "type": "string" } }, "min_stars": { "type": "integer" },
                "pick": { "type": "string", "enum": ["pick", "reject", "none"] }, "to_delete": { "type": "boolean" }, "unrated": { "type": "boolean" },
                "date_from": { "type": "string" }, "date_to": { "type": "string" }, "camera": { "type": "string" }, "lens": { "type": "string" },
                "folder": { "type": "string" }, "path_part": { "type": "string" }, "event": { "type": "string" }, "drive": { "type": "string" },
                "filters": { "type": "array", "items": { "type": "object" }, "description": "Bedingungen auf Aufnahmedaten/Bildqualität wie bei search_photos, z. B. [{\"field\":\"aperture\",\"max\":2.8}]; Felder: list_filter_fields" },
                "scope": { "type": "string", "enum": ["current", "library"] },
            } }),
            false,
            ui(&h, |a| UiReq::Search(a.clone())),
        ),
        Tool::new(
            "compare",
            "Vergleichsansicht steuern: öffnet sie bei Bedarf (Auswahl bzw. aktuelles + nächstes Foto). count = Anzahl Bilder (2–9; mehr nimmt die nächsten der Reihenfolge dazu, weniger nimmt die letzten weg), zoom = fit (einpassen), center (alle auf die Bildmitte) oder focus (jedes auf seinen Fokuspunkt), close=true beendet den Vergleich.",
            obj(json!({
                "count": { "type": "integer", "minimum": 2, "maximum": super::nav::MAX_COMPARE },
                "zoom": { "type": "string", "enum": ["fit", "center", "focus"] },
                "close": { "type": "boolean" },
            })),
            false,
            ui(&h, |a| UiReq::Compare(a.clone())),
        ),
        Tool::new(
            "scan_faces",
            "Gesichter suchen (im Hintergrund, GPU wenn möglich): in einem Ordner samt Unterordnern oder ohne folder in der ganzen Library. Öffnet das Fenster „Personen“ zum Benennen.",
            obj(json!({ "folder": { "type": "string" } })),
            false,
            ui(&h, |a| UiReq::FaceScan(arg_str(a, "folder").map(str::to_string))),
        ),
        Tool::new("face_scan_status", "Fortschritt der Gesichtersuche.", obj(json!({})), true, ui(&h, |_| UiReq::FaceStatus)),
        Tool::new(
            "analysis_stats",
            "Stand der Auswertungen über die ganze Library (wie fotoLib: Library-Statistik → KI & Gesichter): Fotos gesamt, davon klassisch gemessen (quality_measured), \
             mit aktueller KI-Bewertung (ai_rated; ai_outdated = alter Wert, wird neu berechnet), Fotos je Szene, Nacktheits-Wert (nude_rated, nude_likely ab nude_likely_from), \
             Gesichtersuche (durchsuchte Fotos, gefundene Gesichter: benannt, vorgeschlagen, unbekannt, unter den Grenzen, ignoriert) und Personen. Ausgeblendetes zählt nie mit.",
            obj(json!({})),
            true,
            |_| {
                let lib = fotocore::library::Library::open(&fotocore::paths::library_path())?;
                // nie ausgeblendete Inhalte (MCP)
                let a = fotocore::stats::analysis(&lib, false, fotofaces::quality::MODEL_ID, fotofaces::MODEL_ID)?;
                Ok(fotomcp::library::analysis_json(&a))
            },
        ),
        Tool::new(
            "recompute_quality",
            "Bildqualität neu berechnen lassen (klassische Messung und KI-Bewertung): genau eines von folder (samt Unterordnern), album (Name/ID) oder paths (Dateien). \
             Die Fotos werden vorgemerkt und im Hintergrund vor allen anderen gerechnet; bisherige Werte bleiben bis dahin stehen. Ergebnis: Zahl der vorgemerkten Fotos. \
             Fortschritt über get_quality (current) bzw. get_view.",
            obj(json!({
                "folder": { "type": "string" },
                "album": { "type": ["string", "integer"] },
                "paths": { "type": "array", "items": { "type": "string" } },
            })),
            false,
            ui(&h, |a| UiReq::Recompute(a.clone())),
        ),
    ];
    let changed = Arc::new(move || {
        LIB_CHANGED.store(true, Ordering::SeqCst);
        ctx.request_repaint();
    });
    tools.extend(fotomcp::library::tools(fotocore::paths::library_path(), changed));
    let server = Server {
        name: "fotorating",
        version: env!("CARGO_PKG_VERSION"),
        instructions: "fotoRating: Fotos sichten, bewerten (Sterne, Pick/Reject, zu löschen – in XMP-Sidecars), suchen, Alben und Personen. \
            Werkzeuge für die Library (search_photos, set_rating, set_exif, Alben …) und für das offene Fenster (get_view, show_photo, open_view, set_search, compare). \
            Fotos werden nie gelöscht oder verschoben."
            .into(),
        tools,
    };
    fotomcp::spawn(fotomcp::PORT_FOTORATING, server);
    bridge
}

impl App {
    /// Jeden Frame: Anfragen des MCP-Servers beantworten.
    pub(super) fn pump_mcp(&mut self) {
        if LIB_CHANGED.swap(false, Ordering::SeqCst) {
            self.reload_albums();
            self.reload_groups(None);
        }
        let Some(b) = &self.mcp else { return };
        for (req, reply) in b.pending() {
            // Zeigt das Fenster ausgeblendete Inhalte, sieht der KI-Assistent es nicht
            let r = if fotocore::hidden::revealed() { Err(anyhow!("fotoLib ist gerade nicht verfügbar")) } else { self.mcp_request(req) };
            reply.send(r);
        }
    }

    fn photo_of(&self, gi: usize) -> Result<Value> {
        let g = self.groups.get(gi).ok_or_else(|| anyhow!("kein Foto"))?;
        fotomcp::library::photo_json(&self.lib, &g.folder.to_string_lossy(), &g.stem)
    }

    fn mcp_request(&mut self, req: UiReq) -> Result<Value> {
        match req {
            UiReq::View => {
                let source = match &self.source {
                    None => json!(null),
                    Some(Source::Import(id)) => json!({ "import_id": id }),
                    Some(Source::Folder(p)) => json!({ "folder": p }),
                    Some(Source::All) => json!({ "all": true }),
                    Some(Source::Album(id)) => json!({ "album_id": id }),
                    Some(Source::Person(id)) => json!({ "person_id": id }),
                };
                Ok(json!({
                    "source": source,
                    "title": self.title,
                    "mode": match self.mode { Mode::Grid => "gallery", Mode::Loupe => "single", Mode::Compare => "compare", Mode::Persons => "persons", Mode::Duplicates => "duplicates", Mode::Activity => "activity" },
                    "photos_in_view": self.view.len(),
                    "position": if self.view.is_empty() { 0 } else { self.cur + 1 },
                    "rating_filter": self.filter.label(),
                    "search": if self.query_criteria() > 0 { Some(self.query.describe()) } else { None },
                    "selected": self.selected.len(),
                    "current": self.current_idx().map(|i| self.photo_of(i)).transpose()?,
                }))
            }
            UiReq::Selection(limit) => {
                let mut idx = self.targets();
                idx.sort();
                let total = idx.len();
                let photos: Vec<Value> = idx.iter().take(limit).map(|&i| self.photo_of(i)).collect::<Result<_>>()?;
                Ok(json!({ "total": total, "photos": photos }))
            }
            UiReq::Show(path) => {
                if path.is_empty() {
                    bail!("path fehlt");
                }
                let p = PathBuf::from(&path);
                self.pending_select = Some(p.clone());
                self.try_select();
                if self.pending_select.is_some() {
                    let dir = p.parent().ok_or_else(|| anyhow!("ungültiger Pfad"))?.to_path_buf();
                    self.source = None;
                    self.query = Default::default();
                    self.filter = Filter::All;
                    self.open(Source::Folder(dir));
                }
                if self.pending_select.take().is_some() {
                    bail!("„{path}“ ist nicht in der Library (Ordner ggf. erst über „+ Ordner“ aufnehmen)");
                }
                self.mode = Mode::Loupe;
                Ok(json!({ "shown": self.current().and_then(|g| g.display(false)).map(Path::to_path_buf) }))
            }
            UiReq::Open(a) => {
                let src = if arg_bool(&a, "all") == Some(true) {
                    Source::All
                } else if let Some(f) = arg_str(&a, "folder") {
                    Source::Folder(PathBuf::from(f.trim_end_matches('\\')))
                } else if let Some(id) = arg_i64(&a, "import_id") {
                    Source::Import(id)
                } else if a.get("album").is_some_and(|v| !v.is_null()) {
                    let albums = fotocore::album::list(&self.lib.conn)?;
                    let al = arg_i64(&a, "album")
                        .and_then(|id| albums.iter().find(|x| x.id == id))
                        .or_else(|| arg_str(&a, "album").and_then(|n| albums.iter().find(|x| x.name.eq_ignore_ascii_case(n))))
                        .ok_or_else(|| anyhow!("Album nicht gefunden"))?;
                    Source::Album(al.id)
                } else if let Some(name) = arg_str(&a, "person") {
                    let id: i64 = self
                        .lib
                        .conn
                        .query_row("SELECT id FROM persons WHERE name = ?1", [name], |r| r.get(0))
                        .map_err(|_| anyhow!("Person „{name}“ nicht gefunden"))?;
                    self.source = None;
                    self.query = Default::default();
                    self.filter = Filter::All;
                    Source::Person(id)
                } else {
                    bail!("folder, album, import_id, person oder all angeben");
                };
                self.open(src);
                self.mode = Mode::Grid;
                Ok(json!({ "title": self.title, "photos_in_view": self.view.len() }))
            }
            UiReq::Search(a) => {
                let mut extra = Vec::new();
                let q = fotomcp::library::query_from(&a, &mut extra)?;
                let to_library = arg_str(&a, "scope") == Some("library") && self.source != Some(Source::All);
                if to_library {
                    // sonst setzt open() beim Verlassen eines dynamischen Albums die Suche zurück
                    self.source = None;
                }
                self.filter = q.labels;
                self.query = fotocore::album::Query { labels: Filter::All, ..q };
                self.filter_bar = true;
                if to_library {
                    self.open(Source::All);
                } else {
                    self.apply_query();
                }
                Ok(json!({
                    "search": self.effective_query().describe(),
                    "photos_in_view": self.view.len(),
                    "note": (!extra.is_empty()).then_some("In der Oberfläche gilt nur eine Bewertungsbedingung; min_stars wurde neben pick ignoriert"),
                }))
            }
            UiReq::Compare(a) => {
                use super::nav::{CmpZoom, MAX_COMPARE};
                let zoom = match arg_str(&a, "zoom") {
                    None => None,
                    Some("fit") => Some(None),
                    Some("center") => Some(Some(CmpZoom::Center)),
                    Some("focus") => Some(Some(CmpZoom::Focus)),
                    Some(z) => bail!("zoom „{z}“ unbekannt (fit, center, focus)"),
                };
                let count = arg_i64(&a, "count");
                if count.is_some_and(|c| !(2..=MAX_COMPARE as i64).contains(&c)) {
                    bail!("count muss zwischen 2 und {MAX_COMPARE} liegen");
                }
                if arg_bool(&a, "close") == Some(true) {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    }
                    return Ok(json!({ "mode": if self.mode == Mode::Grid { "gallery" } else { "single" } }));
                }
                if self.mode != Mode::Compare {
                    self.enter_compare();
                    if self.mode != Mode::Compare {
                        bail!("Für den Vergleich mindestens zwei Fotos nötig");
                    }
                }
                if let Some(c) = count {
                    let c = c as usize;
                    while self.cmp_items.len() > c {
                        self.compare_remove();
                    }
                    while self.cmp_items.len() < c {
                        let before = self.cmp_items.len();
                        self.compare_add();
                        if self.cmp_items.len() == before {
                            break;
                        }
                    }
                }
                if let Some(z) = zoom {
                    // Zustand so setzen, dass compare_zoom genau das Gewünschte einstellt
                    self.cmp_zoom = None;
                    for v in self.cmp_views.iter_mut() {
                        *v = super::View::default();
                    }
                    match z {
                        None => self.set_status("Vergleich: eingepasst", false),
                        Some(w) => self.compare_zoom(w),
                    }
                }
                let photos: Vec<Value> = self.cmp_items.clone().into_iter().map(|i| self.photo_of(i)).collect::<Result<_>>()?;
                Ok(json!({ "count": photos.len(), "active": self.cmp_active, "zoom": match self.cmp_zoom { None => "fit", Some(CmpZoom::Center) => "center", Some(CmpZoom::Focus) => "focus" }, "photos": photos }))
            }
            UiReq::FaceScan(folder) => {
                match &folder {
                    Some(f) => {
                        let p = PathBuf::from(f);
                        if !p.is_dir() {
                            bail!("„{f}“ ist kein Ordner");
                        }
                        self.faces.scan_folder(&p);
                    }
                    None => self.faces.scan_all(),
                }
                Ok(json!({ "started": true, "scope": folder.unwrap_or_else(|| "ganze Library".into()), "note": "Fortschritt über face_scan_status" }))
            }
            UiReq::Recompute(a) => {
                use fotocore::quality_redo::Scope;
                let has = |k: &str| a.get(k).is_some_and(|v| !v.is_null());
                if ["folder", "album", "paths"].iter().filter(|k| has(k)).count() != 1 {
                    bail!("genau eines von folder, album oder paths angeben");
                }
                let (scope, label) = if let Some(f) = arg_str(&a, "folder") {
                    let f = f.trim_end_matches('\\');
                    if f.is_empty() {
                        bail!("folder ist leer");
                    }
                    (Scope::Folder(f.to_string()), format!("Ordner „{f}“"))
                } else if has("album") {
                    let albums: Vec<fotocore::album::Album> = fotocore::album::list(&self.lib.conn)?.into_iter().filter(|x| !x.hidden).collect();
                    let al = arg_i64(&a, "album")
                        .and_then(|id| albums.iter().find(|x| x.id == id))
                        .or_else(|| arg_str(&a, "album").and_then(|n| albums.iter().find(|x| x.name.eq_ignore_ascii_case(n))))
                        .ok_or_else(|| anyhow!("Album nicht gefunden (list_albums zeigt alle)"))?;
                    (Scope::Album(al.id), format!("Album „{}“", al.name))
                } else {
                    let paths = a.get("paths").and_then(Value::as_array).ok_or_else(|| anyhow!("paths muss eine Liste sein"))?;
                    let items: Vec<(String, String)> =
                        paths.iter().filter_map(Value::as_str).map(|p| fotomcp::library::group_of(&self.lib, p)).collect::<Result<_>>()?;
                    if items.is_empty() {
                        bail!("paths ist leer");
                    }
                    let n = items.len();
                    (Scope::Groups(items), if n == 1 { "1 Foto (MCP)".to_string() } else { format!("{n} Fotos (MCP)") })
                };
                let n = self.recompute_now(scope, label)?;
                let ai = self.settings.ai_quality;
                Ok(json!({
                    "queued": n,
                    "ai_enabled": ai,
                    "note": if n == 0 { "keine messbaren Fotos (Videos und HEIF werden nicht gemessen)" }
                        else if ai { "klassische Messung und KI-Bewertung laufen im Hintergrund" }
                        else { "KI-Bewertung ist in fotoLib ausgeschaltet: nur die klassische Messung läuft, die KI folgt beim Einschalten" },
                }))
            }
            UiReq::FaceStatus => Ok(match self.faces.scan_progress() {
                None => json!({ "running": false, "note": "In dieser Sitzung wurde noch nicht gesucht" }),
                Some(p) => json!({
                    "running": !p.finished, "stage": p.stage, "done": p.done, "total": p.total, "new_faces": p.faces,
                    "names_imported": p.imported, "skipped": p.skipped, "errors": p.errors, "device": p.device,
                    "images_per_second": p.rate, "cancelled": p.cancelled, "error": p.error,
                }),
            }),
        }
    }
}
