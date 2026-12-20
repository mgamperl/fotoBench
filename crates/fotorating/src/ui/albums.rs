//! Suche/Filterleiste, Alben (statisch und dynamisch) und der Stichwort-Abgleich im Hintergrund.
//!
//! Alben fassen Aufnahmen nur zusammen – Dateien werden nie verschoben.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Key, RichText};
use fotocore::activity;
use fotocore::album::{self, AlbumKind, Query};
use fotocore::library::Library;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::{App, Filter};
use crate::db::Source;
use crate::style as st;

/// Suchfeld: Suche startet ab so vielen Zeichen (darunter nur mit Enter).
const SEARCH_MIN_CHARS: usize = 3;
/// Suchfeld: so lange Tipp-Pause, bevor gesucht wird.
const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);
/// Kennung des Stichwort-Menüs in der Filterleiste (auch für den Screenshot-Hook)
pub(super) const PICKER_KEYWORD: &str = "picker-kw";
/// Kennung des Personen-Menüs in der Filterleiste (auch für den Screenshot-Hook)
pub(super) const PICKER_PERSON: &str = "picker-person";
/// Kantenlänge des Personenbilds in der Auswahl „+ Person“
const PERSON_ICON: f32 = 22.0;
/// Zuletzt verwendete bzw. häufigste Stichwörter im Menü „+ Stichwort“ (ohne Suchtext)
const RECENT_SHOWN: usize = 3;
const FREQUENT_SHOWN: usize = 10;

pub(super) enum AlbumDialogKind {
    /// Neues Album; statisch mit diesen Aufnahmen bzw. dynamisch aus dem aktuellen Filter
    New { query: Option<Query>, items: Vec<(String, String)> },
    Rename(i64),
    Delete(i64),
}

pub(super) struct AlbumDialog {
    kind: AlbumDialogKind,
    name: String,
    focus: bool,
    error: Option<String>,
    /// Dynamisch: Anzahl passender Fotos für diesen Filter
    count: Option<(Query, i64)>,
}

impl AlbumDialog {
    fn new(kind: AlbumDialogKind, name: String) -> Self {
        AlbumDialog { kind, name, focus: true, error: None, count: None }
    }
}

/// Vorschläge für Ordner im Pfad, Ereignisse und Laufwerke (aus den Library-Ordnern,
/// jeweils mit Anzahl Aufnahmen).
#[derive(Default)]
pub(super) struct PathHints {
    key: (usize, i64),
    parts: Vec<(String, i64)>,
    events: Vec<(String, i64)>,
    drives: Vec<(String, i64)>,
}

impl PathHints {
    fn build(folders: &[crate::db::FolderInfo]) -> Self {
        use std::collections::HashMap;
        fn add(m: &mut HashMap<String, (String, i64)>, s: &str, n: i64) {
            m.entry(s.to_lowercase()).or_insert_with(|| (s.to_string(), 0)).1 += n;
        }
        let (mut parts, mut events, mut drives) = (HashMap::new(), HashMap::new(), HashMap::new());
        for f in folders {
            let p = f.path.to_string_lossy();
            // Wurzel: `Z:` bzw. `\\nas\freigabe`
            let (root, rest) = if let Some(unc) = p.strip_prefix("\\\\") {
                let mut it = unc.splitn(3, '\\');
                let (server, share) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
                (format!("\\\\{server}\\{share}"), it.next().unwrap_or("").to_string())
            } else {
                let (r, rest) = p.split_once('\\').unwrap_or((&p, ""));
                (r.to_string(), rest.to_string())
            };
            add(&mut drives, &album::normalize_drive(&root), f.groups);
            for c in rest.split('\\').filter(|c| !c.is_empty()) {
                add(&mut parts, c, f.groups);
                // wie die Suche: Datum, Trenner, Ereignis
                let (_, ev) = crate::event::split_name(c);
                if !ev.is_empty() && matches!(c.as_bytes().get(8), Some(b'_' | b' ' | b'-')) {
                    add(&mut events, &ev, f.groups);
                }
            }
        }
        let sorted = |m: HashMap<String, (String, i64)>| {
            let mut v: Vec<(String, i64)> = m.into_values().collect();
            v.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
            v
        };
        PathHints { key: (0, 0), parts: sorted(parts), events: sorted(events), drives: sorted(drives) }
    }
}

/// Abgleich der Sidecars der ganzen Library (Stichwörter und Bewertungen).
pub(super) struct Indexer {
    /// (geprüft, gesamt, fertig, geändert)
    progress: Arc<Mutex<(usize, usize, bool, usize)>>,
    cancel: Arc<AtomicBool>,
    /// Während des Laufs neu angefordert (z. B. nach einem Scan): danach noch einmal
    again: bool,
}

impl App {
    /// Filter inklusive Bewertung.
    pub(super) fn effective_query(&self) -> Query {
        Query { labels: self.filter, ..self.query.clone() }
    }

    /// Anzahl aktiver Suchkriterien (ohne Bewertung).
    pub(super) fn query_criteria(&self) -> usize {
        let q = &self.query;
        q.keywords.len()
            + q.persons.len()
            + q.conds.len()
            + q.color.is_some() as usize
            + [&q.text, &q.date_from, &q.date_to, &q.camera, &q.lens, &q.folder, &q.path_part, &q.event, &q.drive]
                .iter()
                .filter(|s| !s.trim().is_empty())
                .count()
    }

    /// Vorschläge für Pfad/Ereignis/Laufwerk, neu berechnet wenn sich die Ordnerliste ändert.
    fn path_hints(&mut self) -> &PathHints {
        let key = (self.folders.len(), self.folders.iter().map(|f| f.groups).sum::<i64>());
        if self.path_hints.key != key {
            self.path_hints = PathHints { key, ..PathHints::build(&self.folders) };
        }
        &self.path_hints
    }

    /// Bildschirmfoto-Hook: Suche nach Ordner im Pfad, Ereignis und Laufwerk setzen und
    /// den Dialog „Dynamisches Album“ öffnen (es wird nichts angelegt).
    pub(super) fn shot_album_dialog(&mut self) {
        let hints = self.path_hints();
        let pick = |v: &[(String, i64)], want: &str| -> String {
            v.iter().find(|(e, _)| e.to_lowercase().contains(want)).or_else(|| v.iter().max_by_key(|(_, n)| *n)).map(|(e, _)| e.clone()).unwrap_or_default()
        };
        let (part, event, drive) = (pick(&hints.parts, "2025"), pick(&hints.events, "weihnacht"), pick(&hints.drives, ""));
        self.source = None;
        self.query = Query { path_part: part, event, drive, ..Query::default() };
        self.filter = Filter::All;
        self.filter_bar = true;
        self.open(Source::All);
        self.album_dialog = Some(AlbumDialog::new(AlbumDialogKind::New { query: Some(self.effective_query()), items: Vec::new() }, "Weihnachten 2025".into()));
    }

    /// Anzahl Fotos (sichtbar, ganze Bibliothek), auf die ein Filter passt.
    fn count_matches(&self, q: &Query) -> Option<i64> {
        let (cond, args) = q.sql(true);
        let sql = format!(
            "SELECT COUNT(*) FROM (SELECT DISTINCT f.folder, f.stem FROM files f
               LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
               WHERE f.kind IN {} AND {cond} AND {})",
            crate::db::PHOTO_KINDS,
            fotocore::hidden::visible_sql("f")
        );
        self.lib.conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0)).ok()
    }

    fn wide(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.library_wide(&self.lib))
    }

    /// Bewertungsfilter geändert.
    pub(super) fn filter_changed(&mut self) {
        if self.wide() { self.reload_groups(None) } else { self.refresh_view(None) }
        self.scroll_to_cur = true;
    }

    /// Suche geändert: Quelle neu laden.
    pub(super) fn apply_query(&mut self) {
        self.reload_groups(None);
        self.scroll_to_cur = true;
    }

    fn query_edited(&mut self) {
        self.query_dirty = Some(std::time::Instant::now());
    }

    /// Alben, Stichwörter, Personen, Kameras und Objektive für Seitenleiste und Filter neu lesen.
    pub(super) fn reload_albums(&mut self) {
        let conn = &self.lib.conn;
        let reveal = fotocore::hidden::revealed();
        self.albums = album::list(conn)
            .unwrap_or_else(|e| {
                log::warn!("Alben lesen: {e:#}");
                Vec::new()
            })
            .into_iter()
            .filter(|a| reveal || !a.hidden)
            .collect();
        self.album_counts.clear();
        let visible = fotocore::hidden::visible_sql("f");
        let kinds = crate::db::PHOTO_KINDS;
        for a in &self.albums {
            if a.kind == AlbumKind::Dynamic {
                let (cond, args) = a.query.sql(true);
                let sql = format!(
                    "SELECT COUNT(*) FROM (SELECT DISTINCT f.folder, f.stem FROM files f
                       LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
                       WHERE f.kind IN {kinds} AND {cond} AND {visible})"
                );
                if let Ok(n) = conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0)) {
                    self.album_counts.insert(a.id, n);
                }
            }
        }
        // Vorschläge nur aus sichtbaren Aufnahmen: ohne ausgeblendete und – bei „NSFW
        // ausblenden“ – ohne NSFW-Fotos (auch die Autovervollständigung beim Vergeben)
        self.filter_keywords = fotocore::keywords::all_for_suggestions(conn, reveal, fotocore::nsfw::hidden()).unwrap_or_default();
        self.all_keywords = self.filter_keywords.clone();
        self.all_persons = album::person_names(conn).unwrap_or_default();
        let distinct = |col: &str| -> Vec<String> {
            let sql = format!("SELECT DISTINCT {col} FROM files WHERE {col} <> '' AND kind IN {} ORDER BY {col}", crate::db::PHOTO_KINDS);
            conn.prepare(&sql)
                .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
                .unwrap_or_default()
        };
        self.cameras = distinct("camera");
        self.lenses = distinct("lens");
    }

    /// Filter über einen Ordner samt Unterordnern (ganze Bibliothek als Quelle).
    pub(super) fn search_in_folder(&mut self, path: &Path) {
        if self.wide() {
            // aus einem dynamischen Album heraus: dessen Filter nicht übernehmen
            self.source = None;
            self.query = Query::default();
        }
        self.query.folder = path.to_string_lossy().to_string();
        self.filter_bar = true;
        self.open(Source::All);
    }

    // -----------------------------------------------------------------------
    // Filterleiste
    // -----------------------------------------------------------------------

    /// Getippten Suchtext nach der Tipp-Pause übernehmen (aus `poll`, jeden Frame).
    pub(super) fn poll_search_input(&mut self, ctx: &egui::Context) {
        let Some(t) = self.search_due else { return };
        let left = SEARCH_DEBOUNCE.saturating_sub(t.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.search_due = None;
        if self.search_input != self.query.text {
            self.query.text = self.search_input.clone();
            self.search_applied = self.search_input.clone();
            self.apply_query();
        }
    }

    pub(super) fn ui_filter_bar(&mut self, ui: &mut egui::Ui) {
        let mut edited = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::S, space::XS);
            ui.label(RichText::new(tr!("Suche")).font(st::semibold(font::BODY)).color(st::TEXT));

            let ai = fotocore::semantic::available();
            // Von außen gesetzte Suche (Sprung, Album, MCP) ins Feld übernehmen
            if self.query.text != self.search_applied {
                self.search_input = self.query.text.clone();
                self.search_applied = self.query.text.clone();
                self.search_due = None;
            }
            let r = ui.add(
                fotocore::ui_kit::text_field(&mut self.search_input)
                    .hint_text(if ai { tr!("🔍 Ordner, Datei, Stichwort, Bildinhalt") } else { tr!("🔍 Text in Ordner, Datei, Stichwort") })
                    .desired_width(210.0),
            );
            let r = if ai {
                r.on_hover_text(tr!(
                    "Findet den Text in Ordnern, Dateinamen und Stichwörtern – und Fotos, deren Bildinhalt passt (KI), z. B. „Hund am Strand“ oder „sunset“. Englische Begriffe treffen am besten. Ist der Text genau ein Stichwort oder eine Person, wird nur danach gesucht."
                ))
            } else {
                r
            };
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                // Enter sucht sofort, auch mit weniger als drei Zeichen
                self.search_due = None;
                if self.search_input != self.query.text {
                    self.query.text = self.search_input.clone();
                    self.search_applied = self.search_input.clone();
                    self.apply_query();
                }
            } else if r.changed() {
                // Erst ab drei Zeichen (oder leer = Suche aufheben), nach einer Tipp-Pause
                let n = self.search_input.trim().chars().count();
                self.search_due = (n == 0 || n >= SEARCH_MIN_CHARS).then(std::time::Instant::now);
            }
            if ai && fotocore::semantic::applies(&self.query.text) {
                if fotocore::semantic::busy() {
                    ui.add(egui::Spinner::new().size(font::BODY)).on_hover_text(tr!("Suche nach dem Bildinhalt wird vorbereitet (beim ersten Mal wird das Textmodell geladen) …"));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                } else if let Some(e) = fotocore::semantic::last_error() {
                    ui.label(RichText::new("⚠").color(st::WARNING)).on_hover_text(tr!("Suche nach dem Bildinhalt nicht möglich: {e}", e));
                }
            }

            // Stichwörter
            let q = &mut self.query;
            if tag_chips(ui, "#", &mut q.keywords, &mut q.keywords_not, &mut q.keywords_any, ChipTexts::KEYWORDS) {
                edited = true;
            }
            let kws = fotocore::keywords::without_suppressed(&self.filter_keywords, &self.settings.hidden_keyword_suggestions);
            let recent = self.settings.recent_keywords.clone();
            let taken: Vec<String> = self.query.keywords.iter().chain(&self.query.keywords_not).cloned().collect();
            if let Some(k) = self.picker(ui, tr!("+ Stichwort"), PICKER_KEYWORD, &kws, &taken, Some(&recent)) {
                fotocore::keywords::remember_recent(&mut self.settings.recent_keywords, &k);
                self.settings.save();
                self.query.keywords.push(k);
                edited = true;
            }

            // Personen
            let q = &mut self.query;
            if tag_chips(ui, "👤 ", &mut q.persons, &mut q.persons_not, &mut q.persons_any, ChipTexts::PERSONS) {
                edited = true;
            }
            let persons: Vec<(String, i64)> = self.all_persons.clone();
            let taken: Vec<String> = self.query.persons.iter().chain(&self.query.persons_not).cloned().collect();
            if let Some(p) = self.picker(ui, tr!("+ Person"), PICKER_PERSON, &persons, &taken, None) {
                self.query.persons.push(p);
                edited = true;
            }

            ui.add_space(space::S);
            if self.color_filter(ui) {
                edited = true;
            }

            ui.add_space(space::S);
            ui.label(RichText::new(tr!("Datum")).color(st::MUTED));
            for (id, v, hint) in [("from", &mut self.query.date_from, tr!("von …")), ("to", &mut self.query.date_to, tr!("bis …"))] {
                let tip = tr!("Jahr, Monat oder Tag wählen (jeweils einschließlich)");
                if super::date_pick::date_picker(ui, id, v, hint, tip) {
                    edited = true;
                    // Datumsfilter eingetippt: Zeitstrahl dazu zeigen
                    if !v.trim().is_empty() {
                        self.timeline_open = true;
                    }
                }
            }
            if ui
                .selectable_label(self.timeline_open, tr!("Zeitstrahl"))
                .on_hover_text(tr!("Zeitstrahl mit den Fotos je Monat ein- oder ausblenden; darin Zeitraum per Klick oder Ziehen wählen"))
                .clicked()
            {
                self.timeline_open = !self.timeline_open;
            }

            for (label, id, list, value) in [
                (tr!("alle Kameras"), "cam", self.cameras.clone(), &mut self.query.camera),
                (tr!("alle Objektive"), "lens", self.lenses.clone(), &mut self.query.lens),
            ] {
                let shown = if value.is_empty() { label.to_string() } else { value.clone() };
                let before = value.clone();
                egui::ComboBox::from_id_salt(("filter", id)).width(150.0).selected_text(shown).show_ui(ui, |ui| {
                    ui.selectable_value(value, String::new(), label);
                    for c in &list {
                        ui.selectable_value(value, c.clone(), c);
                    }
                });
                if *value != before {
                    edited = true;
                }
            }

            // Aufnahmedaten und Bildqualität (Felder aus `fotocore::filter`)
            if self.ui_cond_filters(ui) {
                edited = true;
            }

            if !self.query.folder.is_empty() {
                let name = Path::new(&self.query.folder).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| self.query.folder.clone());
                if ui.button(tr!("in {name}  ×", name)).on_hover_text(tr!("Nur in {folder} (mit Unterordnern) – klicken zum Entfernen", folder = self.query.folder)).clicked() {
                    self.query.folder.clear();
                    edited = true;
                }
            }

            // Ordner im Pfad, Ereignis (aus Ordnernamen) und Laufwerk – je ein Wert
            let hints = self.path_hints();
            let (parts, events, drives) = (hints.parts.clone(), hints.events.clone(), hints.drives.clone());
            for (which, add, chip, tip, entries) in [
                (0, tr!("+ Ordner"), "📁", tr!("Ordner dieses Namens irgendwo im Pfad (z. B. 2025, mit Unterordnern; * = beliebige Zeichen)"), parts),
                (1, tr!("+ Ereignis"), "📅", tr!("Ereignis im Ordnernamen (JJJJMMTT_Ereignis), z. B. Weihnachten"), events),
                (2, tr!("+ Laufwerk"), "💾", tr!("Nur Fotos auf diesem Laufwerk bzw. dieser Netzwerkfreigabe"), drives),
            ] {
                let value = match which {
                    0 => self.query.path_part.clone(),
                    1 => self.query.event.clone(),
                    _ => self.query.drive.clone(),
                };
                let new = if value.trim().is_empty() {
                    self.picker(ui, add, &format!("picker-path-{which}"), &entries, &[], None)
                } else if ui.button(format!("{chip} {}  ×", value.trim())).on_hover_text(tr!("{tip} – klicken zum Entfernen", tip)).clicked() {
                    Some(String::new())
                } else {
                    None
                };
                if let Some(v) = new {
                    match which {
                        0 => self.query.path_part = v,
                        1 => self.query.event = v,
                        _ => self.query.drive = v,
                    }
                    edited = true;
                }
            }

            ui.add_space(space::S);
            let active = self.query_criteria() > 0 || self.filter != Filter::All;
            if ui.add_enabled(active, egui::Button::new(tr!("Zurücksetzen"))).on_hover_text(tr!("Suche und Bewertungsfilter leeren")).clicked() {
                self.query = Query { folder: String::new(), ..Query::default() };
                self.filter = Filter::All;
                edited = true;
            }
            if !matches!(self.source, Some(Source::All)) && !self.wide() && self.query_criteria() > 0
                && ui.button(tr!("In ganzer Bibliothek")).on_hover_text(tr!("Diese Suche über alle Fotos statt nur in der aktuellen Quelle")).clicked()
            {
                self.open(Source::All);
            }
            // Dynamisches Album: Änderungen speichern
            if let Some(Source::Album(id)) = self.source.clone()
                && let Some(a) = self.albums.iter().find(|a| a.id == id && a.kind == AlbumKind::Dynamic)
                && a.query != self.effective_query()
                && ui.button(RichText::new(tr!("Album „{name}“ aktualisieren", name = a.name)).strong()).clicked()
            {
                match album::set_query(&self.lib.conn, id, &self.effective_query()) {
                    Ok(()) => {
                        self.set_status(tr!("Album aktualisiert"), false);
                        self.reload_albums();
                    }
                    Err(e) => self.set_status(tr!("Album speichern: {e}", e = format!("{e:#}")), true),
                }
            }
            if ui.button(tr!("Als dynamisches Album …")).on_hover_text(tr!("Filter als Album speichern – zeigt immer alle passenden Fotos")).clicked() {
                let mut q = self.effective_query();
                if q.folder.is_empty()
                    && let Some(Source::Folder(f)) = &self.source
                {
                    q.folder = f.to_string_lossy().to_string();
                }
                self.album_dialog = Some(AlbumDialog::new(AlbumDialogKind::New { query: Some(q), items: Vec::new() }, String::new()));
            }
        });
        if !self.timeline_open {
            // beim nächsten Öffnen neu zählen (neue Fotos, geänderte Ausblendung)
            self.timeline_months = None;
        }
        if self.timeline_open && self.ui_search_timeline(ui) {
            edited = true;
        }
        if edited {
            self.query_edited();
        }
    }

    /// Zeitstrahl unter der Suchleiste: Fotos je Monat der ganzen Library (im Hintergrund
    /// gezählt, beim Öffnen neu), gewählter Datumsfilter hervorgehoben. Klick bzw. Ziehen setzt
    /// den Datumsfilter. `true`, wenn sich die Suche geändert hat.
    fn ui_search_timeline(&mut self, ui: &mut egui::Ui) -> bool {
        let load = self.timeline_months.get_or_insert_with(|| {
            let reveal = fotocore::hidden::revealed();
            super::stats::Load::spawn(move |lib| {
                // je Tag zählen, daraus Monate und Wochen für den zoombaren Zeitstrahl
                let days = fotocore::stats::days(&lib.conn, reveal)?;
                Ok((fotocore::stats::month_series(&fotocore::stats::months_from_days(&days)), fotocore::stats::week_series(&days)))
            })
        });
        if load.poll() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        let mut edited = false;
        ui.add_space(space::XS);
        match load {
            super::stats::Load::Ready(series) => {
                let (months, weeks) = &**series;
                if let Some((from, to)) = super::timeline::timeline_zoom(ui, "suche", months, weeks, &self.query.date_from, &self.query.date_to, 48.0) {
                    self.query.date_from = from;
                    self.query.date_to = to;
                    edited = true;
                }
            }
            super::stats::Load::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(tr!("Zähle Fotos je Monat …")).color(st::MUTED));
                });
            }
            super::stats::Load::Failed(e) => {
                ui.label(RichText::new(tr!("Zeitstrahl nicht verfügbar: {e}", e = e.clone())).color(st::REJECT));
            }
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Klick wählt einen Monat bzw. eine Woche, Ziehen einen Zeitraum, Strg+Mausrad zoomt")).color(st::MUTED).font(st::body(font::SMALL)));
            let set = !self.query.date_from.is_empty() || !self.query.date_to.is_empty();
            if set && ui.small_button(tr!("Zeitraum entfernen")).on_hover_text(tr!("Datumsfilter leeren")).clicked() {
                self.query.date_from.clear();
                self.query.date_to.clear();
                edited = true;
            }
            if ui.small_button(tr!("Schließen")).on_hover_text(tr!("Zeitstrahl ausblenden (der Datumsfilter bleibt)")).clicked() {
                self.timeline_open = false;
            }
        });
        edited
    }

    /// Auswahlmenü mit Suchfeld. `entries` = (Text, Anzahl; -1 = ohne Anzahl). Mit `recent`
    /// (Stichwörter) in zwei Abschnitten: zuletzt verwendet, darunter die häufigsten
    /// (`fotocore::keywords::sections`). ↑/↓ markiert, Enter übernimmt den markierten Eintrag
    /// bzw. den getippten Text. Bei Stichwörtern nimmt × einen Vorschlag aus der Liste
    /// (`hidden_keyword_suggestions`); das Menü bleibt dafür bei Klicks darin offen.
    fn picker(&mut self, ui: &mut egui::Ui, title: &str, id: &str, entries: &[(String, i64)], taken: &[String], recent: Option<&[String]>) -> Option<String> {
        use egui::containers::menu::{MenuButton, MenuConfig};
        let mut chosen = None;
        let mut hide: Option<String> = None;
        let mut unhide = false;
        let cfg = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (button, _) = MenuButton::new(title).config(cfg).ui(ui, |ui| {
            ui.set_min_width(260.0);
            // Pfeiltasten gehören der Liste, nicht dem Textfeld
            let (down, up) = ui.input_mut(|i| (i.consume_key(egui::Modifiers::NONE, Key::ArrowDown), i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)));
            let r = ui.add(fotocore::ui_kit::text_field(&mut self.picker_text).hint_text(tr!("tippen zum Suchen …")).desired_width(f32::INFINITY).id_salt(id));
            r.request_focus();
            if r.changed() {
                self.picker_sel = 0;
            }
            let typed = self.picker_text.trim().to_lowercase();
            let sections: Vec<(Option<&str>, Vec<(String, i64)>)> = match recent {
                Some(recent) => {
                    let s = fotocore::keywords::sections(entries, recent, &typed, taken, RECENT_SHOWN, FREQUENT_SHOWN);
                    vec![(Some(tr!("Zuletzt verwendet")), s.recent), (Some(if typed.is_empty() { tr!("Am häufigsten") } else { tr!("Treffer") }), s.others)]
                }
                None => vec![(
                    None,
                    entries
                        .iter()
                        .filter(|(e, _)| !taken.iter().any(|t| t.eq_ignore_ascii_case(e)))
                        .filter(|(e, _)| typed.is_empty() || e.to_lowercase().contains(&typed))
                        .take(300)
                        .cloned()
                        .collect(),
                )],
            };
            let total: usize = sections.iter().map(|(_, v)| v.len()).sum();
            if down && total > 0 {
                self.picker_sel = (self.picker_sel + 1).min(total - 1);
            }
            if up {
                self.picker_sel = self.picker_sel.saturating_sub(1);
            }
            self.picker_sel = self.picker_sel.min(total.saturating_sub(1));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                // Enter: markierten Treffer bzw. den getippten Text übernehmen
                let marked = sections.iter().flat_map(|(_, v)| v.iter()).nth(self.picker_sel);
                chosen = marked.map(|(e, _)| e.clone()).or_else(|| (!typed.is_empty()).then(|| self.picker_text.trim().to_string()));
            }
            ui.separator();
            if total == 0 {
                ui.label(RichText::new(if entries.is_empty() { tr!("noch keine vorhanden") } else { tr!("keine Treffer") }).color(st::FAINT));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                let mut i = 0;
                for (heading, list) in &sections {
                    if list.is_empty() {
                        continue;
                    }
                    if let Some(h) = heading {
                        if i > 0 {
                            ui.add_space(space::XS);
                        }
                        ui.label(RichText::new(*h).font(st::semibold(font::SMALL)).color(st::MUTED));
                    }
                    for (e, n) in list {
                        let text = if *n >= 0 { format!("{e}   ({n})") } else { e.clone() };
                        let r = if id == PICKER_PERSON {
                            // Personen mit kleinem Personenbild (eckig wie die Gesichtskacheln)
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(PERSON_ICON), egui::Sense::hover());
                                match self.faces.person_cover(e) {
                                    Some(tex) => {
                                        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                                        egui::Image::new((tex.id(), rect.size())).uv(uv).corner_radius(fotocore::theme::radius::SMALL).paint_at(ui, rect);
                                    }
                                    None => {
                                        ui.painter().rect_filled(rect, fotocore::theme::radius::SMALL, st::IMAGE_BG);
                                    }
                                }
                                ui.selectable_label(i == self.picker_sel, text)
                            })
                            .inner
                        } else if recent.is_some() {
                            // Stichwörter: × nimmt den Vorschlag aus der Liste
                            ui.horizontal(|ui| {
                                let r = ui.selectable_label(i == self.picker_sel, text);
                                if ui.small_button("×").on_hover_text(tr!("Aus den Vorschlägen entfernen (die Fotos behalten das Stichwort)")).clicked() {
                                    hide = Some(e.clone());
                                }
                                r
                            })
                            .inner
                        } else {
                            ui.selectable_label(i == self.picker_sel, text)
                        };
                        if (down || up) && i == self.picker_sel {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            chosen = Some(e.clone());
                        }
                        i += 1;
                    }
                }
            });
            let n_hidden = self.settings.hidden_keyword_suggestions.len();
            if recent.is_some() && n_hidden > 0 {
                ui.separator();
                if ui
                    .small_button(tr!("Entfernte Vorschläge zurückholen ({n})", n = n_hidden))
                    .on_hover_text(tr!("Alle mit × entfernten Stichwörter wieder vorschlagen"))
                    .clicked()
                {
                    unhide = true;
                }
            }
            if chosen.is_some() {
                ui.close();
            }
        });
        if let Some(k) = hide {
            fotocore::keywords::suppress(&mut self.settings.hidden_keyword_suggestions, &mut self.settings.recent_keywords, &k);
            self.settings.save();
            self.set_status(tr!("„{k}“ wird nicht mehr vorgeschlagen", k), false);
        }
        if unhide {
            self.settings.hidden_keyword_suggestions.clear();
            self.settings.save();
            self.set_status(tr!("Entfernte Stichwort-Vorschläge werden wieder angezeigt"), false);
        }
        if button.clicked() {
            self.picker_text.clear();
            self.picker_sel = 0;
        }
        if self.picker_open.as_deref() == Some(id) {
            // Screenshot-Hook: Menü wie nach einem Klick öffnen
            self.picker_open = None;
            self.picker_text.clear();
            self.picker_sel = 0;
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&button));
        }
        chosen
    }

    // -----------------------------------------------------------------------
    // Seitenleiste
    // -----------------------------------------------------------------------

    pub(super) fn ui_albums_section(&mut self, ui: &mut egui::Ui, open: &mut Option<Source>) {
        if !self.section_header(ui, "alben", tr!("Bibliothek & Alben"), None) {
            return;
        }
        let total: i64 = self.folders.iter().map(|f| f.groups).sum();
        let sel = self.source == Some(Source::All);
        let sub = if sel && self.query_criteria() > 0 { Some(self.query.describe()) } else { None };
        if super::sidebar::source_row(ui, sel, tr!("Alle Fotos"), sub.as_deref(), total as usize).on_hover_text(tr!("Ganze Bibliothek – mit der Suche filtern (Strg+F)")).clicked() {
            *open = Some(Source::All);
        }
        let mut action: Option<AlbumDialogKind> = None;
        let mut export: Option<i64> = None;
        for a in self.albums.clone() {
            let sel = self.source == Some(Source::Album(a.id));
            let (sub, count) = match a.kind {
                AlbumKind::Static => ("Album".to_string(), a.items),
                AlbumKind::Dynamic => (tr!("Dynamisch · {query}", query = a.query.describe()), self.album_counts.get(&a.id).copied().unwrap_or(0)),
            };
            let r = super::sidebar::source_row(ui, sel, &a.name, Some(&sub), count as usize);
            let r = r.on_hover_text(match a.kind {
                AlbumKind::Static => tr!("Statisches Album: Fotos über das Kontextmenü hinzufügen/entfernen").to_string(),
                AlbumKind::Dynamic => tr!("Dynamisches Album: {query}", query = a.query.describe()),
            });
            if r.clicked() {
                *open = Some(Source::Album(a.id));
            }
            r.context_menu(|ui| {
                if ui.button(tr!("Öffnen")).clicked() {
                    *open = Some(Source::Album(a.id));
                    ui.close();
                }
                if ui.button(tr!("Umbenennen …")).clicked() {
                    action = Some(AlbumDialogKind::Rename(a.id));
                    ui.close();
                }
                if ui.button(tr!("Exportieren …")).on_hover_text(tr!("Fotos des Albums in einen Ordner kopieren (JPG/RAW, Videos, Sidecars); die Originale bleiben unverändert")).clicked() {
                    export = Some(a.id);
                    ui.close();
                }
                self.recompute_button(ui, tr!("Bildqualität neu berechnen …"), |_| (fotocore::quality_redo::Scope::Album(a.id), tr!("Album „{name}“", name = a.name)));
                if a.kind == AlbumKind::Dynamic && ui.button(tr!("Mit aktuellem Filter überschreiben")).clicked() {
                    match album::set_query(&self.lib.conn, a.id, &self.effective_query()) {
                        Ok(()) => self.set_status(tr!("Album „{name}“: {query}", name = a.name, query = self.effective_query().describe()), false),
                        Err(e) => self.set_status(tr!("Album speichern: {e}", e = format!("{e:#}")), true),
                    }
                    self.reload_albums();
                    ui.close();
                }
                ui.separator();
                if ui.button(tr!("Album löschen …")).clicked() {
                    action = Some(AlbumDialogKind::Delete(a.id));
                    ui.close();
                }
            });
        }
        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            ui.menu_button(tr!("+ Album"), |ui| {
                ui.set_min_width(260.0);
                let items = self.selection_items();
                if ui.button(tr!("Leeres Album")).clicked() {
                    action = Some(AlbumDialogKind::New { query: None, items: Vec::new() });
                    ui.close();
                }
                if ui.add_enabled(!items.is_empty(), egui::Button::new(tr!("Album aus Auswahl ({n})", n = items.len()))).clicked() {
                    action = Some(AlbumDialogKind::New { query: None, items });
                    ui.close();
                }
                if ui.button(tr!("Dynamisches Album: {query}", query = self.effective_query().describe())).on_hover_text(tr!("Speichert den aktuellen Filter")).clicked() {
                    action = Some(AlbumDialogKind::New { query: Some(self.effective_query()), items: Vec::new() });
                    ui.close();
                }
            });
        });
        if let Some(id) = export {
            self.open_export(ui.ctx(), id);
        }
        if let Some(kind) = action {
            let name = match &kind {
                AlbumDialogKind::Rename(id) => self.albums.iter().find(|a| a.id == *id).map(|a| a.name.clone()).unwrap_or_default(),
                _ => String::new(),
            };
            self.album_dialog = Some(AlbumDialog::new(kind, name));
        }
    }

    /// Aufnahmen der Auswahl bzw. das aktuelle Foto (Ordner, Dateiname ohne Endung).
    fn selection_items(&self) -> Vec<(String, String)> {
        self.targets().iter().filter_map(|&i| self.groups.get(i)).map(|g| (g.folder.to_string_lossy().to_string(), g.stem.clone())).collect()
    }

    /// Album-Änderung protokollieren (Aktivität mit Rückgängig).
    fn log_album(&mut self, kind: activity::Kind, label: String, album_id: i64, items: &[(String, String)], undo: Option<activity::Undo>) {
        let mut rec = activity::Record::new(activity::FOTOLIB, kind, label);
        rec.album = Some(album_id);
        rec.items = items.iter().map(|(f, s)| self.item_of(Path::new(f), s)).collect();
        rec.undo = undo;
        self.log_record(rec);
    }

    /// Welche der Aufnahmen stehen noch nicht im Album?
    fn not_in_album(&self, id: i64, items: &[(String, String)]) -> Vec<(String, String)> {
        let Ok(mut st) = self.lib.conn.prepare("SELECT 1 FROM album_items WHERE album_id = ?1 AND folder = ?2 AND stem = ?3") else { return items.to_vec() };
        items.iter().filter(|(f, s)| !st.exists(rusqlite::params![id, f, s]).unwrap_or(false)).cloned().collect()
    }

    /// Einträge im Kontextmenü eines Fotos.
    pub(super) fn album_menu(&mut self, ui: &mut egui::Ui, targets: &[usize]) {
        let items: Vec<(String, String)> =
            targets.iter().filter_map(|&i| self.groups.get(i)).map(|g| (g.folder.to_string_lossy().to_string(), g.stem.clone())).collect();
        let n = items.len();
        ui.menu_button(if n > 1 { tr!("{n} Fotos zu Album hinzufügen", n) } else { tr!("Zu Album hinzufügen").into() }, |ui| {
            ui.set_min_width(220.0);
            let statics: Vec<(i64, String)> = self.albums.iter().filter(|a| a.kind == AlbumKind::Static).map(|a| (a.id, a.name.clone())).collect();
            for (id, name) in statics {
                if ui.button(&name).clicked() {
                    let fresh = self.not_in_album(id, &items);
                    match album::add_items(&self.lib.conn, id, &items) {
                        Ok(k) => {
                            if !fresh.is_empty() {
                                let label = trn!(fresh.len(), "{n} Foto zu „{name}“ hinzugefügt", "{n} Fotos zu „{name}“ hinzugefügt", name = name.clone());
                                self.log_album(activity::Kind::AlbumAdd, label, id, &fresh, Some(activity::Undo::AlbumAdded { album: id, items: fresh.clone() }));
                            }
                            let more = if k < n { tr!(" ({n} waren schon drin)", n = n - k) } else { String::new() };
                            self.set_status(tr!("{k} zu „{name}“ hinzugefügt{more}", k, name, more), false)
                        }
                        Err(e) => self.set_status(tr!("Album: {e}", e = format!("{e:#}")), true),
                    }
                    // Ausgeblendetes Album: Vorschauen der neuen Fotos aus dem gemeinsamen Cache nehmen
                    super::relocate_private_previews();
                    self.reload_albums();
                    ui.close();
                }
            }
            if !self.albums.is_empty() {
                ui.separator();
            }
            if ui.button(tr!("Neues Album …")).clicked() {
                self.album_dialog = Some(AlbumDialog::new(AlbumDialogKind::New { query: None, items: items.clone() }, String::new()));
                ui.close();
            }
        });
        if let Some(Source::Album(id)) = self.source.clone()
            && let Some(a) = self.albums.iter().find(|a| a.id == id && a.kind == AlbumKind::Static).cloned()
            && ui.button(tr!("Aus Album „{name}“ entfernen", name = a.name)).on_hover_text(tr!("Nur aus dem Album – das Foto bleibt erhalten")).clicked()
        {
            let present: Vec<(String, String)> = items.iter().filter(|it| self.not_in_album(id, std::slice::from_ref(*it)).is_empty()).cloned().collect();
            match album::remove_items(&self.lib.conn, id, &items) {
                Ok(k) => {
                    if !present.is_empty() {
                        let label = trn!(present.len(), "{n} Foto aus „{name}“ entfernt", "{n} Fotos aus „{name}“ entfernt", name = a.name.clone());
                        self.log_album(activity::Kind::AlbumRemove, label, id, &present, Some(activity::Undo::AlbumRemoved { album: id, items: present.clone() }));
                    }
                    self.set_status(tr!("{k} aus „{name}“ entfernt", k, name = a.name), false)
                }
                Err(e) => self.set_status(tr!("Album: {e}", e = format!("{e:#}")), true),
            }
            self.reload_albums();
            self.reload_groups(None);
            ui.close();
        }
    }

    pub(super) fn ui_album_dialog(&mut self, ctx: &egui::Context) {
        if self.album_dialog.is_none() {
            return;
        }
        // Dynamisch: Trefferzahl nach jeder Änderung am Filter neu zählen
        let stale = match &self.album_dialog {
            Some(AlbumDialog { kind: AlbumDialogKind::New { query: Some(q), .. }, count, .. }) if count.as_ref().map(|c| &c.0) != Some(q) => Some(q.clone()),
            _ => None,
        };
        if let Some(q) = stale {
            let n = self.count_matches(&q).unwrap_or(-1);
            if let Some(d) = &mut self.album_dialog {
                d.count = Some((q, n));
            }
        }
        self.path_hints();
        let hints = &self.path_hints;
        let Some(d) = &mut self.album_dialog else { return };
        let mut action = 0; // 1 = ausführen, 2 = abbrechen
        let names: Vec<String> = self.albums.iter().map(|a| a.name.to_lowercase()).collect();
        fotocore::ui_kit::dialog(ctx, "album-dialog", 440.0, false, |ui| {
            let (title, hint) = match &d.kind {
                AlbumDialogKind::New { query: Some(q), .. } => (tr!("Dynamisches Album").to_string(), tr!("Zeigt immer alle Fotos mit: {query}", query = q.describe())),
                AlbumDialogKind::New { items, .. } if items.is_empty() => (tr!("Neues Album").to_string(), tr!("Fotos später über das Kontextmenü hinzufügen.").to_string()),
                AlbumDialogKind::New { items, .. } => (tr!("Neues Album").to_string(), trn!(items.len(), "Mit {n} ausgewählten Foto.", "Mit {n} ausgewählten Fotos.")),
                AlbumDialogKind::Rename(_) => (tr!("Album umbenennen").to_string(), String::new()),
                AlbumDialogKind::Delete(_) => (tr!("Album „{name}“ löschen?", name = d.name), tr!("Nur das Album wird gelöscht – die Fotos bleiben, wo sie sind.").to_string()),
            };
            ui.label(RichText::new(title).font(st::semibold(font::TITLE)));
            if !hint.is_empty() {
                ui.add_space(space::XS);
                ui.label(RichText::new(hint).color(st::MUTED));
            }
            if let AlbumDialogKind::New { query: Some(q), .. } = &mut d.kind {
                ui.add_space(space::M);
                album_path_fields(ui, q, hints);
                if let Some((_, n)) = &d.count {
                    ui.add_space(space::XS);
                    let (text, color) = match *n {
                        n if n < 0 => (tr!("Trefferzahl unbekannt").to_string(), st::FAINT),
                        0 => (tr!("Passt derzeit auf kein Foto").to_string(), st::WARNING),
                        n => (trn!(n, "Passt derzeit auf {n} Foto", "Passt derzeit auf {n} Fotos"), st::MUTED),
                    };
                    ui.label(RichText::new(text).color(color));
                }
            }
            ui.add_space(space::M);
            let deleting = matches!(d.kind, AlbumDialogKind::Delete(_));
            if !deleting {
                let r = ui.add(fotocore::ui_kit::text_field(&mut d.name).hint_text(tr!("Name, z. B. Urlaub Kreta")).desired_width(f32::INFINITY));
                if d.focus {
                    r.request_focus();
                    d.focus = false;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    action = 1;
                }
            }
            let name = d.name.trim().to_lowercase();
            let dup = !deleting && matches!(d.kind, AlbumDialogKind::New { .. }) && names.contains(&name);
            if dup {
                ui.label(RichText::new(tr!("Ein Album mit diesem Namen gibt es schon.")).color(st::WARNING));
            }
            if let Some(e) = &d.error {
                ui.label(RichText::new(e).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let ok_text = if deleting { tr!("Löschen") } else if matches!(d.kind, AlbumDialogKind::Rename(_)) { tr!("Umbenennen") } else { tr!("Anlegen") };
                if ui.add_enabled(deleting || !name.is_empty(), egui::Button::new(RichText::new(ok_text).strong())).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        if action == 2 || (action == 1 && !matches!(self.album_dialog.as_ref().map(|d| &d.kind), Some(AlbumDialogKind::Delete(_))) && self.album_dialog.as_ref().is_some_and(|d| d.name.trim().is_empty())) {
            self.album_dialog = None;
            return;
        }
        if action != 1 {
            return;
        }
        let d = self.album_dialog.take().unwrap();
        let conn = &self.lib.conn;
        let res = match &d.kind {
            AlbumDialogKind::New { query, items } => album::create(conn, &d.name, query.as_ref()).and_then(|id| {
                if !items.is_empty() {
                    album::add_items(conn, id, items)?;
                }
                Ok(Some(id))
            }),
            AlbumDialogKind::Rename(id) => album::rename(conn, *id, &d.name).map(|_| None),
            AlbumDialogKind::Delete(id) => album::delete(conn, *id).map(|_| None),
        };
        match res {
            Ok(new) => {
                match (&d.kind, new) {
                    (AlbumDialogKind::New { items, .. }, Some(id)) => {
                        let label = tr!("Album „{name}“ angelegt", name = d.name.trim());
                        let items = items.clone();
                        self.log_album(activity::Kind::AlbumCreate, label, id, &items, Some(activity::Undo::AlbumCreated { album: id }));
                    }
                    (AlbumDialogKind::Rename(id), _) => {
                        let label = tr!("Album umbenannt in „{name}“", name = d.name.trim());
                        self.log_album(activity::Kind::AlbumCreate, label, *id, &[], None);
                    }
                    _ => {}
                }
                self.reload_albums();
                if let AlbumDialogKind::Delete(id) = d.kind {
                    self.set_status(tr!("Album „{name}“ gelöscht (Fotos unverändert)", name = d.name), false);
                    if self.source == Some(Source::Album(id)) {
                        self.source = None;
                        self.query = Query::default();
                        self.filter = Filter::All;
                        self.open(Source::All);
                    }
                } else if let Some(id) = new {
                    self.set_status(tr!("Album „{name}“ angelegt", name = d.name.trim()), false);
                    self.settings.collapsed_sections.retain(|s| s != "alben");
                    if matches!(d.kind, AlbumDialogKind::New { query: Some(_), .. }) {
                        // eigener Filter ist jetzt das Album
                        self.source = None;
                        self.open(Source::Album(id));
                    }
                } else if let Some(Source::Album(_)) = &self.source {
                    let src = self.source.clone().unwrap();
                    self.title = crate::db::source_title(&self.lib, &src);
                }
            }
            Err(e) => self.album_dialog = Some(AlbumDialog { error: Some(format!("{e:#}")), ..d }),
        }
    }

    // -----------------------------------------------------------------------
    // Abgleich im Hintergrund
    // -----------------------------------------------------------------------

    pub(super) fn start_indexer(&mut self) {
        if let Some(ix) = &mut self.indexer {
            ix.again = true;
            return;
        }
        let progress = Arc::new(Mutex::new((0, 0, false, 0)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p2, c2) = (progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let res = Library::open_default().and_then(|lib| {
                fotocore::keywords::index_all(&lib, &c2, |done, total| {
                    let mut p = p2.lock().unwrap();
                    p.0 = done;
                    p.1 = total;
                })
            });
            let mut p = p2.lock().unwrap();
            match res {
                Ok(n) => p.3 = n,
                Err(e) => log::error!("Stichwörter abgleichen: {e:#}"),
            }
            p.2 = true;
        });
        self.indexer = Some(Indexer { progress, cancel, again: false });
    }

    pub(super) fn pump_indexer(&mut self) {
        let Some(ix) = &self.indexer else { return };
        let (done, changed) = {
            let p = ix.progress.lock().unwrap();
            (p.2, p.3)
        };
        if !done {
            return;
        }
        let again = ix.again && !ix.cancel.load(Ordering::Relaxed);
        self.indexer = None;
        if changed > 0 {
            log::info!("Stichwort-Abgleich: {changed} Aufnahmen aktualisiert");
            self.reload_albums();
            if self.wide() || self.query_criteria() > 0 {
                self.reload_groups(None);
            }
        }
        if again {
            self.start_indexer();
        }
    }

    pub(super) fn ui_indexer_progress(&mut self, ui: &mut egui::Ui) {
        let Some(ix) = &self.indexer else { return };
        let (done, total) = {
            let p = ix.progress.lock().unwrap();
            (p.0, p.1)
        };
        // Nur zeigen, wenn es spürbar dauert
        if total < 2000 || done >= total {
            return;
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(tr!("Stichwörter abgleichen: {done} / {total}", done, total)).color(st::MUTED))
                .on_hover_text(tr!("Liest Stichwörter und Bewertungen aus den XMP-Sidecars, damit die Suche über die ganze Bibliothek funktioniert"));
        });
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        // Beim Beenden nicht auf den Abgleich warten
        if !self.progress.lock().map(|p| p.2).unwrap_or(true) {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Album-Dialog (dynamisch): Datum, Ordner im Pfad, Ereignis und Laufwerk direkt einstellen.
fn album_path_fields(ui: &mut egui::Ui, q: &mut Query, hints: &PathHints) {
    let label = |ui: &mut egui::Ui, t: &str| {
        ui.label(RichText::new(t).color(st::MUTED));
    };
    egui::Grid::new("album-path-fields").num_columns(2).spacing(egui::vec2(space::S, space::XS)).show(ui, |ui| {
        label(ui, tr!("Aufnahmedatum"));
        ui.horizontal(|ui| {
            let tip = tr!("Jahr (2025), Monat (2025-12) oder Tag (2025-12-24), jeweils einschließlich");
            ui.add(fotocore::ui_kit::text_field(&mut q.date_from).hint_text(tr!("von JJJJ-MM-TT")).desired_width(118.0)).on_hover_text(tip);
            ui.label("–");
            ui.add(fotocore::ui_kit::text_field(&mut q.date_to).hint_text(tr!("bis JJJJ-MM-TT")).desired_width(118.0)).on_hover_text(tip);
        });
        ui.end_row();

        label(ui, tr!("Ordner im Pfad"));
        ui.add(fotocore::ui_kit::text_field(&mut q.path_part).hint_text(tr!("z. B. 2025 oder 2025\\12")).desired_width(260.0))
            .on_hover_text(tr!("Ein Ordner dieses Namens kommt irgendwo im Pfad vor – Fotos in allen Unterordnern zählen mit. * = beliebige Zeichen, z. B. 2025*"));
        ui.end_row();

        label(ui, tr!("Ereignis"));
        ui.horizontal(|ui| {
            ui.add(fotocore::ui_kit::text_field(&mut q.event).hint_text(tr!("z. B. Weihnachten")).desired_width(226.0))
                .on_hover_text(tr!("Ereignis im Ordnernamen (JJJJMMTT_Ereignis) enthält diesen Text"));
            let typed = q.event.trim().to_lowercase();
            ui.menu_button("▾", |ui| {
                let shown: Vec<&(String, i64)> = hints.events.iter().filter(|(e, _)| typed.is_empty() || e.to_lowercase().contains(&typed)).take(300).collect();
                if shown.is_empty() {
                    ui.label(RichText::new(tr!("keine Ereignisse gefunden")).color(st::FAINT));
                }
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (e, n) in shown {
                        if ui.selectable_label(false, format!("{e}   ({n})")).clicked() {
                            q.event = e.clone();
                            ui.close();
                        }
                    }
                });
            })
            .response
            .on_hover_text(tr!("Ereignisse aus den Ordnernamen"));
        });
        ui.end_row();

        label(ui, tr!("Laufwerk"));
        let shown = if q.drive.trim().is_empty() { tr!("alle Laufwerke").to_string() } else { album::normalize_drive(&q.drive) };
        egui::ComboBox::from_id_salt("album-drive").width(260.0).selected_text(shown).show_ui(ui, |ui| {
            ui.selectable_value(&mut q.drive, String::new(), tr!("alle Laufwerke"));
            for (d, n) in &hints.drives {
                ui.selectable_value(&mut q.drive, d.clone(), format!("{d}   ({n})"));
            }
        });
        ui.end_row();
    });
}

/// Texte der Chips für Stichwörter bzw. Personen (Schlüssel für `tr`).
struct ChipTexts {
    remove: &'static str,
    exclude: &'static str,
    include: &'static str,
    all_tip: &'static str,
    any_tip: &'static str,
}

impl ChipTexts {
    const KEYWORDS: ChipTexts = ChipTexts {
        remove: fotocore::tk!("Stichwort entfernen – Rechtsklick: ausschließen"),
        exclude: fotocore::tk!("Ausschließen (Fotos ohne dieses Stichwort)"),
        include: fotocore::tk!("Wieder einschließen (Fotos mit diesem Stichwort)"),
        all_tip: fotocore::tk!("Fotos mit allen diesen Stichwörtern – klicken: mit einem davon"),
        any_tip: fotocore::tk!("Fotos mit mindestens einem dieser Stichwörter – klicken: mit allen"),
    };
    const PERSONS: ChipTexts = ChipTexts {
        remove: fotocore::tk!("Person entfernen – Rechtsklick: ausschließen"),
        exclude: fotocore::tk!("Ausschließen (Fotos ohne diese Person)"),
        include: fotocore::tk!("Wieder einschließen (Fotos mit dieser Person)"),
        all_tip: fotocore::tk!("Fotos mit allen diesen Personen – klicken: mit einer davon"),
        any_tip: fotocore::tk!("Fotos mit mindestens einer dieser Personen – klicken: mit allen"),
    };
}

/// Chips gewählter Stichwörter bzw. Personen: Klick entfernt, Rechtsklick schließt aus
/// („ohne …“) bzw. wieder ein; ab zwei gewählten ein Umschalter „alle“ / „eine davon“.
/// `true`, wenn sich etwas geändert hat.
fn tag_chips(ui: &mut egui::Ui, prefix: &str, include: &mut Vec<String>, exclude: &mut Vec<String>, any: &mut bool, t: ChipTexts) -> bool {
    use fotocore::i18n::t as tt;
    let (mut remove, mut to_exclude, mut remove_not, mut to_include) = (None, None, None, None);
    for (i, v) in include.iter().enumerate() {
        let r = ui.button(format!("{prefix}{v}  ×")).on_hover_text(tt(t.remove));
        if r.clicked() {
            remove = Some(i);
        }
        r.context_menu(|ui| {
            if ui.button(tt(t.exclude)).clicked() {
                to_exclude = Some(i);
                ui.close();
            }
        });
    }
    if include.len() >= 2 {
        let (label, tip) = if *any { (tr!("eine davon"), t.any_tip) } else { (tr!("alle"), t.all_tip) };
        if ui.add(egui::Button::new(RichText::new(label).color(st::MUTED)).small()).on_hover_text(tt(tip)).clicked() {
            *any = !*any;
            return true;
        }
    }
    for (i, v) in exclude.iter().enumerate() {
        let text = tr!("ohne {what}", what = format!("{prefix}{v}"));
        let r = ui.button(RichText::new(format!("{text}  ×")).color(st::WARNING)).on_hover_text(tr!("Ausschluss entfernen – Rechtsklick: wieder einschließen"));
        if r.clicked() {
            remove_not = Some(i);
        }
        r.context_menu(|ui| {
            if ui.button(tt(t.include)).clicked() {
                to_include = Some(i);
                ui.close();
            }
        });
    }
    if let Some(i) = remove {
        include.remove(i);
    } else if let Some(i) = to_exclude {
        let v = include.remove(i);
        exclude.push(v);
    } else if let Some(i) = remove_not {
        exclude.remove(i);
    } else if let Some(i) = to_include {
        let v = exclude.remove(i);
        include.push(v);
    } else {
        return false;
    }
    true
}
