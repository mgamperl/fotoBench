//! Laden und Zustand: Quellen (Importe, Ordner, Alben, Suche) öffnen, Aufnahmen laden und
//! filtern, Ergebnisse des Laders und der Ordner-Scans einarbeiten (`poll`) sowie die
//! Ladeaufträge für Vorschauen und Infos planen (`want…`, `plan_background`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, TextureOptions};
use fotocore::library::Library;
use fotocore::tr;

use crate::db::{self, Source};
use crate::folder_tree;
use crate::loader::{Done, Job, Level};

use super::{App, Mode, Scan, Filter, SYNC_INLINE};

/// Miniaturen so viele Positionen vor und nach dem aktuellen Bild vorladen. Zusammen mit dem
/// Vorladen rund um den sichtbaren Bereich der Galerie (`PREFETCH_THUMBS`) unter der Grenze des
/// Textur-Caches (600) bleiben: Vorher waren es 300 je Richtung; wer von der aktuellen Stelle
/// wegscrollte, wollte mehr Miniaturen, als der Cache hält – sie wurden ständig verdrängt und
/// neu dekodiert (24 Uploads je Frame ohne Ende).
const THUMB_AROUND: usize = 120;
/// Qualitäts-Analyse: höchstens so viele noch nicht gemessene Aufnahmen je Richtung anfordern.
const ANALYZE_AHEAD: usize = 48;
/// Höchstens so viele neue Texturen je Frame hochladen; der Rest folgt im nächsten Frame
/// (sonst stockt der Frame, wenn die Lader viele Vorschauen auf einmal fertig haben).
const UPLOADS_PER_FRAME: u32 = 24;
/// … und nicht länger als so viele Millisekunden je Frame.
const UPLOAD_BUDGET_MS: u64 = 8;

/// Schneller Zugriff von Foto-Pfad bzw. Ordner auf Gruppen (Index in `App::groups`). Ein
/// Durchlauf über alle Gruppen je Analyse-Ergebnis kostete bei 60.000 Aufnahmen im Debug-Build
/// 250 ms je Frame. Nach dem Neuladen der Gruppen ([`GroupIndex::invalidate`]) und wenn ein
/// Treffer nicht mehr passt, wird der Index beim nächsten Zugriff neu aufgebaut. Schlüssel
/// sind die Pfade als Zeichenfolge: `PathBuf` hasht Komponente für Komponente, der Aufbau für
/// 60.000 Aufnahmen dauerte damit über 150 ms.
#[derive(Default)]
pub(super) struct GroupIndex {
    photo: HashMap<OsString, usize>,
    folder: HashMap<OsString, Vec<usize>>,
    built_for: usize,
}

impl GroupIndex {
    fn rebuild(&mut self, groups: &[db::Group]) {
        self.photo.clear();
        self.folder.clear();
        self.photo.reserve(groups.len());
        for (i, g) in groups.iter().enumerate() {
            if let Some(p) = g.photo() {
                self.photo.insert(p.as_os_str().to_owned(), i);
            }
            match self.folder.get_mut(g.folder.as_os_str()) {
                Some(v) => v.push(i),
                None => {
                    self.folder.insert(g.folder.as_os_str().to_owned(), vec![i]);
                }
            }
        }
        self.built_for = groups.len();
    }

    /// Gruppen wurden neu geladen.
    pub(super) fn invalidate(&mut self) {
        self.built_for = usize::MAX;
    }

    /// Sorgt für einen aktuellen Index; `stale` = ein Treffer passte nicht.
    fn ensure(&mut self, groups: &[db::Group], stale: bool) {
        if stale || self.built_for != groups.len() {
            self.rebuild(groups);
        }
    }

    /// Gruppe mit diesem Foto. Fehlt es (z. B. Ergebnis zu einer vorher offenen Quelle), wird
    /// nicht neu aufgebaut.
    fn by_photo(&mut self, groups: &[db::Group], path: &Path) -> Option<usize> {
        let ok = |i: &usize| groups.get(*i).is_some_and(|g| g.photo() == Some(path));
        self.ensure(groups, false);
        let hit = self.photo.get(path.as_os_str()).copied();
        if hit.is_some_and(|i| !ok(&i)) {
            self.ensure(groups, true);
            return self.photo.get(path.as_os_str()).copied().filter(ok);
        }
        hit
    }

    /// Gruppen im Ordner `dir` (ohne Unterordner).
    fn in_folder(&mut self, groups: &[db::Group], dir: &Path) -> Vec<usize> {
        let ok = |v: &Vec<usize>| v.iter().all(|&i| groups.get(i).is_some_and(|g| g.folder == dir));
        self.ensure(groups, false);
        if !self.folder.get(dir.as_os_str()).is_none_or(ok) {
            self.ensure(groups, true);
        }
        self.folder.get(dir.as_os_str()).cloned().unwrap_or_default()
    }
}

/// Positionen rund um `cur` (abwechselnd danach und davor), für die `want` einen Pfad liefert –
/// höchstens `per_side` je Richtung, das aktuelle zuerst.
fn analysis_window<'a>(n: usize, cur: usize, per_side: usize, want: impl Fn(usize) -> Option<&'a Path>) -> Vec<(usize, PathBuf)> {
    let mut out = Vec::new();
    if n == 0 {
        return out;
    }
    let cur = cur.min(n - 1);
    if let Some(p) = want(cur) {
        out.push((cur, p.to_path_buf()));
    }
    let (mut after, mut before) = (0, 0);
    let (mut up, mut down) = (cur + 1, cur);
    while (after < per_side && up < n) || (before < per_side && down > 0) {
        if after < per_side && up < n {
            if let Some(p) = want(up) {
                out.push((up, p.to_path_buf()));
                after += 1;
            }
            up += 1;
        }
        if before < per_side && down > 0 {
            down -= 1;
            if let Some(p) = want(down) {
                out.push((down, p.to_path_buf()));
                before += 1;
            }
        }
    }
    out
}

impl App {
    pub(super) fn reload_sources(&mut self) {
        self.reload_nsfw();
        self.hidden = if fotocore::hidden::revealed() { Default::default() } else { fotocore::hidden::Hidden::load(&self.lib.conn).unwrap_or_default() };
        match (db::imports(&self.lib), db::folders(&self.lib), db::roots(&self.lib), db::change_stamp(&self.lib)) {
            (Ok(i), Ok(mut f), Ok(r), Ok(s)) => {
                self.add_created_folders(&mut f, &r);
                self.imports = i;
                self.folder_tree = folder_tree::build(&f);
                self.folders = f;
                self.roots = r.into_iter().filter(|p| !self.hidden.folder_hidden(p)).collect();
                self.stamp = s;
                // Beim ersten Mal Wurzeln und jeweils den neuesten Unterordner aufklappen
                if !self.settings.folder_tree_init && !self.folder_tree.is_empty() {
                    self.settings.folder_tree_init = true;
                    for n in &self.folder_tree {
                        self.settings.expanded_folders.push(folder_tree::key(&n.path));
                        if let Some(c) = n.children.first() {
                            self.settings.expanded_folders.push(folder_tree::key(&c.path));
                        }
                    }
                    self.settings.save();
                }
            }
            (a, b, c, d) => {
                let e = [a.err(), b.err(), c.err(), d.err()].into_iter().flatten().next().map(|e| format!("{e:#}")).unwrap_or_default();
                self.set_status(tr!("Library lesen: {e}", e), true);
            }
        }
    }

    pub(super) fn open(&mut self, src: Source) {
        if self.source.as_ref() != Some(&src) && !self.folded.is_empty() {
            self.folded.clear();
            self.folded_gen += 1;
        }
        // Dynamisches Album verlassen: dessen Filter nicht mitnehmen
        let was_dynamic = self.source.as_ref().is_some_and(|s| matches!(s, Source::Album(_)) && s.library_wide(&self.lib));
        if was_dynamic && self.source.as_ref() != Some(&src) {
            self.query = Default::default();
            self.filter = Filter::All;
        }
        match &src {
            Source::All => {}
            Source::Album(id) => {
                if let Ok(Some(a)) = fotocore::album::get(&self.lib.conn, *id)
                    && a.kind == fotocore::album::AlbumKind::Dynamic
                {
                    self.filter = a.query.labels;
                    self.query = fotocore::album::Query { labels: Filter::All, ..a.query };
                    self.filter_bar = true;
                }
            }
            Source::Import(id) => {
                self.settings.last_import = Some(*id);
                self.settings.last_folder = None;
            }
            Source::Folder(p) => {
                // Ausgeblendete Ordner nicht als „zuletzt geöffnet“ in den Einstellungen festhalten
                if !self.hidden.folder_hidden(p) {
                    self.settings.last_folder = Some(p.to_string_lossy().to_string());
                }
                let p = p.clone();
                self.reveal_folder(&p);
            }
            Source::Person(_) => {}
        }
        self.settings.save();
        self.title = db::source_title(&self.lib, &src);
        self.source = Some(src);
        self.selected.clear();
        self.anchor = None;
        // Eine neue Quelle beginnt oben: ohne alte Ansicht gibt es kein „aktuelles Foto“, das
        // `reload_groups` in der neuen Liste suchen würde (sonst sprang die Galerie zur Stelle,
        // an der das erste Foto des alten Ordners in der neuen Liste steht)
        self.cur = 0;
        self.view.clear();
        self.grid_anchor = None;
        self.reload_groups(None);
        // Neue Quelle beginnt in der Galerie (wer ein bestimmtes Foto zeigen will, schaltet
        // danach selbst auf das Einzelbild)
        if matches!(self.mode, Mode::Loupe | Mode::Compare) {
            self.mode = Mode::Grid;
        }
        self.scroll_to_cur = true;
    }

    /// Lädt die Gruppen der aktuellen Quelle neu und behält Position/Auswahl bei.
    pub(super) fn reload_groups(&mut self, keep: Option<(String, String)>) {
        let Some(src) = self.source.clone() else { return };
        let keep = keep.or_else(|| self.current().map(|g| g.key()));
        // Foto, das an seiner Bildschirmstelle bleiben soll (über den Neuaufbau als Schlüssel)
        let anchor = self.scroll_anchor().map(|(gi, dy)| (self.groups[gi].key(), dy));
        let sel_keys: HashSet<(String, String)> = self.selected.iter().filter_map(|&i| self.groups.get(i)).map(|g| g.key()).collect();
        let cmp_keys: Vec<(String, String)> = self.cmp_items.iter().filter_map(|&i| self.groups.get(i)).map(|g| g.key()).collect();
        match db::load_groups(&self.lib, &src, &self.effective_query()) {
            Ok(mut gs) => {
                // Große Suchergebnisse hält der Hintergrund-Abgleich aktuell
                if gs.len() <= SYNC_INLINE
                    && let Err(e) = db::sync_labels(&self.lib, &mut gs)
                {
                    self.set_status(tr!("Sidecars lesen: {e}", e = format!("{e:#}")), true);
                }
                self.subfolder_view = db::apply_order(&mut gs, &src, self.settings.library_order == crate::config::LibraryOrder::Newest, self.settings.by_subfolder);
                self.groups = gs;
                self.group_index.invalidate();
                self.series_index.get_mut().invalidate();
            }
            Err(e) => {
                self.set_status(tr!("Quelle laden: {e}", e = format!("{e:#}")), true);
                self.groups.clear();
            }
        }
        let index: HashMap<(String, String), usize> = self.groups.iter().enumerate().map(|(i, g)| (g.key(), i)).collect();
        self.selected = sel_keys.iter().filter_map(|k| index.get(k).copied()).collect();
        self.cmp_items = cmp_keys.iter().filter_map(|k| index.get(k).copied()).collect();
        if self.cmp_items.len() < 2 && self.mode == Mode::Compare {
            self.mode = Mode::Loupe;
        }
        let anchor = anchor.and_then(|(k, dy)| index.get(&k).map(|&gi| (gi, dy)));
        // Die alte Ansicht zeigt auf die alten Gruppen und taugt nicht als Ersatz für `keep`
        self.view.clear();
        self.apply_view(keep.and_then(|k| index.get(&k).copied()), anchor);
        self.try_select();
    }

    /// Wählt die beim Start übergebene Datei aus (sobald sie geladen ist) und zeigt sie in der Lupe.
    pub(super) fn try_select(&mut self) {
        let Some(want) = self.pending_select.clone() else { return };
        let want_s = want.to_string_lossy().to_lowercase();
        let stem = want.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        let dir = want.parent().map(folder_tree::key).unwrap_or_default();
        let found = self.groups.iter().position(|g| g.members.iter().any(|m| m.path.to_string_lossy().to_lowercase() == want_s))
            .or_else(|| self.groups.iter().position(|g| g.stem.to_lowercase() == stem && folder_tree::key(&g.folder) == dir));
        let Some(gi) = found else { return };
        if !self.view.contains(&gi) {
            self.filter = Filter::All;
            self.view = (0..self.groups.len()).collect();
            self.view_gen += 1;
        }
        if let Some(pos) = self.view.iter().position(|&i| i == gi) {
            self.cur = pos;
            self.selected.clear();
            self.mode = Mode::Loupe;
            self.scroll_to_cur = true;
            self.pending_select = None;
        }
    }

    /// Wendet den Filter an. `keep` = Gruppe, die aktuell bleiben soll. Gescrollt wird nicht:
    /// Das aktuelle bzw. erste sichtbare Foto bleibt an seiner Bildschirmstelle – auch bei
    /// Aktualisierungen im Hintergrund (Sidecar-Abgleich, Stichwörter). Wer zum aktuellen Foto
    /// scrollen will (Nutzeraktion), setzt danach `scroll_to_cur`.
    pub(super) fn refresh_view(&mut self, keep: Option<usize>) {
        let anchor = self.scroll_anchor();
        self.apply_view(keep, anchor);
    }

    /// Wie [`Self::refresh_view`]; `anchor` = (Gruppe, Abstand zur Oberkante), die an ihrer
    /// Stelle bleiben soll.
    fn apply_view(&mut self, keep: Option<usize>, anchor: Option<(usize, f32)>) {
        let keep = keep.or_else(|| self.view.get(self.cur).copied());
        let (color, hide_nsfw) = (self.query.color, fotocore::nsfw::hidden());
        self.view = (0..self.groups.len())
            .filter(|&i| {
                let g = &self.groups[i];
                // Farbe und NSFW filtert schon die Abfrage; hier für Änderungen seit dem Laden
                self.filter.matches(&g.labels) && color.is_none_or(|c| g.color == c) && !(hide_nsfw && g.nsfw())
            })
            .collect();
        self.view_gen += 1;
        let anchor = anchor.and_then(|(gi, dy)| self.view.iter().position(|&i| i == gi).map(|p| (p, dy)));
        self.grid_anchor = anchor;
        // Ist das aktuelle Foto herausgefallen, wird das an der gehaltenen Stelle aktuell
        // (statt des ersten der Liste, das irgendwo weit oben stünde)
        let fallback = anchor.map(|(p, _)| p).unwrap_or(0);
        self.cur = keep.and_then(|k| self.view.iter().position(|&i| i == k)).unwrap_or(fallback).min(self.view.len().saturating_sub(1));
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        // Ergebnisse der Lader; Texturen nur begrenzt je Frame hochladen
        let t0 = Instant::now();
        let mut uploads = 0u32;
        let mut analyses: HashMap<PathBuf, (db::Analysis, fotocore::quality::Row)> = HashMap::new();
        let mut folders: HashMap<PathBuf, HashMap<String, fotocore::quality::Row>> = HashMap::new();
        loop {
            if uploads >= UPLOADS_PER_FRAME || t0.elapsed() > Duration::from_millis(UPLOAD_BUDGET_MS) {
                // Rest im nächsten Frame
                ctx.request_repaint();
                break;
            }
            let Some(done) = self.loader.try_recv() else { break };
            match done {
                Done::Image { path, level, result } => match result {
                    Ok(img) => {
                        let opts = match level {
                            Level::Thumb => TextureOptions::LINEAR,
                            Level::Screen => TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR },
                            Level::Full => TextureOptions {
                                magnification: egui::TextureFilter::Nearest,
                                mipmap_mode: Some(egui::TextureFilter::Linear),
                                ..TextureOptions::LINEAR
                            },
                        };
                        let tex = ctx.load_texture(format!("{}#{level:?}", path.display()), img, opts);
                        uploads += 1;
                        self.frame_log.upload();
                        self.tex.insert(path, level, tex);
                    }
                    Err(e) => {
                        self.tex.failed.insert((path, level), e);
                    }
                },
                Done::Info { path, result } => {
                    if let Ok(info) = result {
                        self.infos.insert(path, info);
                    }
                }
                Done::Analysis { path, result, folder } => {
                    // Fehler: leere Werte merken, damit nicht ständig neu angefordert wird
                    analyses.insert(path, result.unwrap_or_default());
                    // Serienränge der Nachbarn im selben Ordner übernehmen
                    if let Some((dir, rows)) = folder {
                        folders.insert(dir, rows.into_iter().map(|(s, r)| (s.to_lowercase(), r)).collect());
                    }
                }
            }
        }
        if !analyses.is_empty() || !folders.is_empty() {
            // neue Messungen können Serien bilden oder ändern
            self.series_index.get_mut().invalidate();
        }
        // Analysen über den Index einarbeiten (kein Durchlauf über alle Gruppen je Ergebnis)
        for (path, (a, q)) in analyses {
            if let Some(i) = self.group_index.by_photo(&self.groups, &path) {
                self.groups[i].analysis = Some(a);
                self.groups[i].quality = Some(q);
            }
        }
        for (dir, rows) in folders {
            for i in self.group_index.in_folder(&self.groups, &dir) {
                if let Some(r) = rows.get(&self.groups[i].stem.to_lowercase()) {
                    self.groups[i].quality = Some(*r);
                }
            }
        }
        // Ergebnisse des Sidecar-Schreibers
        while let Ok(o) = self.writer.rx.try_recv() {
            if let Some(e) = o.error {
                self.set_status(tr!("{stem}: XMP schreiben fehlgeschlagen: {e}", stem = o.stem, e), true);
            }
        }
        // Ordner-Scans
        let mut finished = false;
        let mut errors = Vec::new();
        self.scans.retain(|s| {
            let p = s.progress.lock().unwrap();
            if p.2 {
                finished = true;
                if let Some(e) = &p.3 {
                    errors.push(tr!("{folder} einlesen fehlgeschlagen: {e}", folder = s.root.display(), e));
                }
            }
            !p.2
        });
        for e in errors {
            self.set_status(e, true);
        }
        self.pump_scans();
        if finished {
            self.start_indexer();
            self.reload_sources();
            if let Some(dir) = self.pending_open.take() {
                // Ordner mit Fotos direkt öffnen, sonst den ersten Unterordner
                let target = self
                    .folders
                    .iter()
                    .find(|f| f.path == dir)
                    .or_else(|| self.folders.iter().find(|f| f.path.starts_with(&dir)))
                    .map(|f| f.path.clone());
                if let Some(t) = target {
                    self.open(Source::Folder(t));
                }
            } else if self.groups.is_empty() {
                self.reload_groups(None);
            }
        }
        // Neue Importe von fotoSync / geänderte Library
        if self.last_poll.elapsed() > Duration::from_secs(3) {
            self.last_poll = Instant::now();
            if let Ok(s) = db::change_stamp(&self.lib) {
                if s != self.stamp {
                    let new_import = s.0 > self.stamp.0;
                    self.reload_sources();
                    if new_import && self.groups.is_empty() {
                        if let Some(i) = self.imports.first() {
                            self.open(Source::Import(i.id));
                        }
                    } else {
                        self.reload_groups(None);
                    }
                    if new_import {
                        self.set_status(tr!("Neuer Import in der Library"), false);
                    }
                }
            }
        }
        // Fenster wieder im Vordergrund: Sidecars auf Änderungen anderer Programme prüfen
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused {
            if self.groups.len() <= SYNC_INLINE {
                if let Ok(n) = db::sync_labels(&self.lib, &mut self.groups) {
                    if n > 0 {
                        self.set_status(fotocore::trn!(n, "{n} Bewertung aus Sidecars übernommen", "{n} Bewertungen aus Sidecars übernommen"), false);
                    }
                }
            } else if self.label_sync.is_none() {
                // Viele Aufnahmen: Sidecars im Hintergrund prüfen, das Fenster bleibt bedienbar
                let groups = self.groups.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx2 = ctx.clone();
                std::thread::spawn(move || {
                    let mut gs = groups.clone();
                    let res = Library::open_default().and_then(|lib| db::sync_labels(&lib, &mut gs));
                    let changed = match res {
                        Ok(_) => gs
                            .iter()
                            .zip(&groups)
                            .filter(|(n, o)| n.labels != o.labels || n.color != o.color || n.keywords != o.keywords)
                            .map(|(n, _)| (n.key(), n.labels, n.color, n.keywords.clone()))
                            .collect(),
                        Err(e) => {
                            log::warn!("Sidecars abgleichen: {e:#}");
                            Vec::new()
                        }
                    };
                    let _ = tx.send(changed);
                    ctx2.request_repaint();
                });
                self.label_sync = Some(rx);
            }
        }
        if let Some(rx) = &self.label_sync
            && let Ok(changed) = rx.try_recv()
        {
            self.label_sync = None;
            if !changed.is_empty() {
                let index: HashMap<(String, String), usize> = self.groups.iter().enumerate().map(|(i, g)| (g.key(), i)).collect();
                let mut n = 0;
                for (k, labels, color, kws) in changed {
                    if let Some(&i) = index.get(&k) {
                        let g = &mut self.groups[i];
                        if g.labels != labels || g.color != color {
                            n += 1;
                        }
                        g.labels = labels;
                        g.color = color;
                        g.keywords = kws;
                    }
                }
                if n > 0 {
                    self.refresh_view(None);
                    self.set_status(fotocore::trn!(n, "{n} Bewertung aus Sidecars übernommen", "{n} Bewertungen aus Sidecars übernommen"), false);
                }
            }
        }
        self.was_focused = focused;
        self.pump_indexer();
        self.poll_search_input(ctx);
        // Suchtext fertig übersetzt: Suche mit Bildinhalt neu laden
        if self.semantic_ready.swap(false, std::sync::atomic::Ordering::Relaxed) && !self.query.text.trim().is_empty() {
            self.apply_query();
        }
        if self.query_dirty.is_some_and(|t| t.elapsed() > Duration::from_millis(350)) {
            self.query_dirty = None;
            self.apply_query();
        }
    }

    /// Stellt einen Ordner zum Einlesen in die Warteschlange.
    pub(super) fn start_scan(&mut self, root: PathBuf) {
        // Ausgeblendete Ordner nicht einlesen
        if self.scans.iter().any(|s| s.root == root) || self.hidden.folder_hidden(&root) {
            return;
        }
        let progress = Arc::new(Mutex::new((0usize, 0usize, false, None)));
        self.scans.push(Scan { root, started: false, progress });
        self.pump_scans();
    }

    /// Startet den nächsten wartenden Scan, wenn gerade keiner läuft.
    fn pump_scans(&mut self) {
        if self.scans.iter().any(|s| s.started) {
            return;
        }
        let Some(s) = self.scans.first_mut() else { return };
        s.started = true;
        let p2 = s.progress.clone();
        let r2 = s.root.clone();
        std::thread::spawn(move || {
            let res = Library::open_default().and_then(|lib| {
                db::scan_root(&lib, &r2, |found, added| {
                    let mut p = p2.lock().unwrap();
                    p.0 = found;
                    p.1 = added;
                })
            });
            let mut p = p2.lock().unwrap();
            if let Err(e) = res {
                log::error!("Scan {}: {e:#}", r2.display());
                p.3 = Some(format!("{e:#}"));
            }
            p.2 = true;
        });
    }

    pub(super) fn want(&mut self, job: Job, prio: i64) {
        let e = self.wanted.entry(job).or_insert(prio);
        if *e < prio {
            *e = prio;
        }
    }

    pub(super) fn want_image(&mut self, path: &Path, level: Level, prio: i64) {
        if self.nsfw_blocked(path) {
            return;
        }
        // Schon geladen: als benutzt markieren, damit der Cache Gewünschtes zuletzt verdrängt
        if !self.tex.touch(path, level) {
            self.want(Job::Image(path.to_path_buf(), level), prio);
        }
    }

    pub(super) fn want_info(&mut self, path: &Path, prio: i64) {
        if !self.infos.contains_key(path) {
            self.want(Job::Info(path.to_path_buf()), prio);
        }
    }

    /// Vorladen rund um das aktuelle Bild und Hintergrundarbeit für die ganze Liste.
    pub(super) fn plan_background(&mut self) {
        let cur = self.cur as i64;
        let in_detail = self.mode != Mode::Grid;
        // Nachbarn: Bildschirmvorschau
        for d in [1i64, -1, 2, -2, 3] {
            let p = cur + d;
            if p < 0 || p >= self.view.len() as i64 {
                continue;
            }
            if let Some(path) = self.display_path(self.view[p as usize]) {
                let base = if in_detail { 800 } else { 300 };
                self.want_image(&path, Level::Screen, base - d.abs() * 50);
                self.want_info(&path, base - d.abs() * 50 - 1);
            }
        }
        // Original des aktuellen Bildes vorab dekodieren, wenn man kurz verweilt
        if in_detail && self.last_nav.elapsed() > Duration::from_millis(350) {
            if let Some(path) = self.current_idx().and_then(|g| self.display_path(g)).filter(|p| !fotocore::group::is_video(p)) {
                if self.tex.get(&path, Level::Screen).is_some() {
                    self.want_image(&path, Level::Full, 600);
                }
            }
        }
        // Qualitäts-Analyse: aktuelles zuerst, dann die nächsten noch nicht gemessenen in
        // Aufnahme-Reihenfolge rund um das aktuelle. Nur ein kleines Fenster je Frame anfordern –
        // der Plan entsteht jeden Frame neu, und bei 60.000 Aufnahmen kosteten Aufträge für die
        // ganze Liste mehr als eine Sekunde je Frame (Debug). Was gemessen ist, fällt heraus,
        // dann rücken die nächsten nach.
        let n = self.view.len();
        for (k, path) in analysis_window(n, self.cur, ANALYZE_AHEAD, |k| {
            let g = &self.groups[self.view[k]];
            if g.quality.is_some() || g.video().is_some() { None } else { g.photo() }
        }) {
            let dist = (k as i64 - cur).unsigned_abs() as i64;
            let prio = if dist == 0 { 450 } else { 40 - (dist * 40 / n.max(1) as i64) };
            let job = Job::Analyze(path);
            let e = self.wanted.entry(job).or_insert(prio);
            *e = (*e).max(prio);
        }
        // Miniaturen rund um das aktuelle Bild vorladen (nur das Fenster, nicht die ganze Liste)
        let lo = self.cur.saturating_sub(THUMB_AROUND);
        let hi = (self.cur + THUMB_AROUND).min(n);
        for k in lo..hi {
            if let Some(p) = self.groups[self.view[k]].display(self.raw_mode)
                && !self.tex.touch(p, Level::Thumb)
            {
                let dist = (k as i64 - cur).unsigned_abs() as i64;
                let prio = 100 - (dist * 50 / n.max(1) as i64);
                let e = self.wanted.entry(Job::Image(p.to_path_buf(), Level::Thumb)).or_insert(prio);
                *e = (*e).max(prio);
            }
        }
    }

    pub(super) fn submit_jobs(&mut self) {
        let wanted = std::mem::take(&mut self.wanted);
        self.loader.replace(wanted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyse_nur_rund_um_das_aktuelle() {
        let paths: Vec<PathBuf> = (0..20).map(|i| PathBuf::from(format!("{i}.jpg"))).collect();
        // gerade Positionen sind schon gemessen
        let want = |k: usize| (k % 2 == 1).then(|| paths[k].as_path());
        let got: Vec<usize> = analysis_window(20, 9, 2, want).into_iter().map(|(k, _)| k).collect();
        // aktuelles zuerst, dann abwechselnd danach/davor, je Richtung höchstens zwei
        assert_eq!(got, vec![9, 11, 7, 13, 5]);
        // am Rand: nur in eine Richtung, nichts doppelt
        let got: Vec<usize> = analysis_window(20, 0, 3, want).into_iter().map(|(k, _)| k).collect();
        assert_eq!(got, vec![1, 3, 5]);
        assert!(analysis_window(0, 0, 3, want).is_empty());
        // cur hinter dem Ende (alte Position)
        let got: Vec<usize> = analysis_window(20, 99, 1, want).into_iter().map(|(k, _)| k).collect();
        assert_eq!(got, vec![19, 17]);
    }

    fn group(folder: &str, stem: &str) -> db::Group {
        let path = PathBuf::from(format!("{folder}\\{stem}.jpg"));
        db::Group {
            folder: PathBuf::from(folder),
            stem: stem.into(),
            members: vec![db::Member { path, kind: fotocore::library::Kind::Jpeg }],
            taken: String::new(),
            camera: String::new(),
            lens: String::new(),
            labels: Default::default(),
            color: fotocore::xmp::ColorLabel::None,
            analysis: None,
            quality: None,
            keywords: Vec::new(),
            persons: Vec::new(),
        }
    }

    #[test]
    fn gruppen_index() {
        let mut gs = vec![group("C:\\a", "1"), group("C:\\a", "2"), group("C:\\b", "1")];
        let mut ix = GroupIndex::default();
        assert_eq!(ix.by_photo(&gs, Path::new("C:\\b\\1.jpg")), Some(2));
        assert_eq!(ix.in_folder(&gs, Path::new("C:\\a")), vec![0, 1]);
        assert_eq!(ix.by_photo(&gs, Path::new("C:\\x\\1.jpg")), None);
        // neu geladen, gleiche Länge, andere Reihenfolge: Treffer passt nicht mehr → neu aufbauen
        gs.swap(0, 2);
        assert_eq!(ix.by_photo(&gs, Path::new("C:\\b\\1.jpg")), Some(0));
        assert_eq!(ix.in_folder(&gs, Path::new("C:\\a")), vec![1, 2]);
    }
}
