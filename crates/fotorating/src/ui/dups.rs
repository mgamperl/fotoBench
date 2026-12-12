//! Reiter „Duplikate“: byte-gleiche Fotos in der ganzen Library finden ([`fotocore::dups`]),
//! je Gruppe eine Aufnahme zum Behalten vorschlagen und die übrigen Kopien über den
//! Löschdialog in den Papierkorb verschieben. Bewertung und Alben wandern vorher auf die
//! behaltene Aufnahme. Die Liste ist nach den beteiligten Ordnern (Gruppen mit denselben
//! Ordnern zusammen) oder nach dem bevorzugten Ordner der behaltenen Aufnahme gruppiert; jeder
//! Abschnitt lässt sich gesamt übernehmen – nur die sicheren ([`DupGroup::is_safe`]) oder alle.
//! Die Liste lässt sich auf einen Ordner filtern. Nie über MCP.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, FontId, Layout, Pos2, Rect, RichText, Sense, UiBuilder, Vec2};
use fotocore::dups::{self, DupGroup, Progress};
use fotocore::i18n;
use fotocore::library::Library;
use fotocore::theme::{font, radius, space};
use fotocore::{tk, tr, trn};

use super::resort::{display_file, short_path};
use super::{App, Mode};
use crate::purge::Item;
use crate::style as st;

const ROW: f32 = 214.0;
const THUMB: f32 = 132.0;
const CARD: f32 = 360.0;
/// Höhe der Abschnittsüberschrift
const HEAD: f32 = 44.0;

/// Erklärung „sicher“ für die Schaltflächen
const SAFE_TIP: &str = tk!("Nur Gruppen, deren behaltene Aufnahme in einem bevorzugten Ordner (★) liegt und bei denen keine zu löschende Kopie in einem bevorzugten Ordner liegt (außer im gleichnamigen Ordner ohne Ereignis, z. B. 20160701 neben 20160701_Geburt). Liegt im bevorzugten Ordner die schlechtere Fassung, kommt die bessere dorthin und behält Namen und XMP von dort – vorher wird gefragt");

/// Zeile der Duplikatliste
enum Row {
    /// Abschnitt: Schlüssel (zum Einklappen), Titel, Tooltip (volle Pfade), die Gruppen darin
    /// und ob er eingeklappt ist
    Head { key: String, title: String, tip: String, members: Vec<usize>, collapsed: bool },
    Group(usize),
}

enum State {
    /// noch nie gesucht
    Idle,
    Scanning { rx: Receiver<anyhow::Result<Vec<DupGroup>>>, progress: Arc<Mutex<Progress>>, cancel: Arc<AtomicBool> },
    Ready,
}

pub(super) struct DupsView {
    state: State,
    groups: Vec<DupGroup>,
    error: Option<String>,
    found_at: Option<String>,
    /// Gruppen (Schlüssel), deren Kopien gerade gelöscht werden
    applying: Vec<String>,
    shots: Option<Shots>,
    /// Stand der Vorberechnung im Hintergrund (fotoSync/fotoLib)
    prepared: Option<dups::Prepared>,
    prepared_rx: Option<Receiver<dups::Prepared>>,
    prepared_at: Option<Instant>,
    /// Bevorzugte Ordner (wichtigster zuerst); `None` = noch nicht geladen
    prefs: Option<Vec<PathBuf>>,
    prefs_open: bool,
    /// Nur Gruppen mit mindestens einer Aufnahme in diesem Ordner (oder darunter);
    /// ohne Laufwerk ein Teil des Pfads
    filter: String,
    /// Abschnitte nach beteiligten Ordnern (sonst nach bevorzugtem Ordner)
    by_folders: bool,
    /// Eingeklappte Abschnitte (Schlüssel aus [`Row::Head`]); bleiben über neue Suchen erhalten.
    /// Ihre Gruppen zählen nicht zu den angezeigten (Sammel-Übernahme oben).
    collapsed: std::collections::HashSet<String>,
}

struct Shots {
    dir: PathBuf,
    step: usize,
    at: Instant,
}

impl DupsView {
    pub(super) fn new() -> DupsView {
        DupsView {
            state: State::Idle,
            groups: Vec::new(),
            error: None,
            found_at: None,
            applying: Vec::new(),
            shots: std::env::var_os("FOTORATING_DUPS_SHOTS").map(|d| Shots { dir: PathBuf::from(d), step: 0, at: Instant::now() }),
            prepared: None,
            prepared_rx: None,
            prepared_at: None,
            prefs: None,
            prefs_open: false,
            filter: std::env::var("FOTORATING_DUPS_FILTER").unwrap_or_default(),
            // Testhilfe: FOTORATING_DUPS_GROUP=pref zeigt die Abschnitte nach bevorzugtem Ordner
            by_folders: std::env::var("FOTORATING_DUPS_GROUP").map_or(true, |v| v != "pref"),
            collapsed: Default::default(),
        }
    }
}

/// Liegt mindestens eine Aufnahme der Gruppe im gefilterten Ordner?
fn matches_filter(g: &DupGroup, filter: &str) -> bool {
    let f = filter.trim().trim_end_matches('\\');
    if f.is_empty() {
        return true;
    }
    let absolute = f.contains(":\\") || f.starts_with("\\\\") || f.starts_with('/');
    let low = f.to_lowercase();
    g.copies.iter().any(|c| {
        if absolute {
            fotocore::library::path_under(&c.folder, Path::new(f))
        } else {
            c.folder.to_string_lossy().to_lowercase().contains(&low)
        }
    })
}

/// Zu löschende Kopien und ihre Bild-/Videodateien (ohne Formate, die zur behaltenen
/// Aufnahme wandern; Sidecars zählt erst die Rückfrage). Mit `prefs`: Gruppen mit
/// [`DupGroup::safe_upgrade`] zählen wie beim Übernehmen als Tausch (eine Kopie weg, gelöscht
/// werden die schlechteren und doppelten Dateien).
fn delete_counts(groups: &[DupGroup], idx: &[usize], prefs: Option<&[PathBuf]>) -> (usize, usize) {
    let (mut copies, mut files) = (0, 0);
    for g in idx.iter().filter_map(|&i| groups.get(i)) {
        if let Some(up) = prefs.and_then(|p| g.safe_upgrade(p)) {
            copies += 1;
            files += up.removed().len();
            continue;
        }
        for (_, c) in g.removable() {
            copies += 1;
            files += c.files.iter().filter(|f| !g.transfers.iter().any(|t| t.0 == f.0)).count();
        }
    }
    (copies, files)
}

/// „3 Kopien · 7 Dateien“
fn count_label((copies, files): (usize, usize)) -> String {
    format!("{} · {}", trn!(copies, "{n} Kopie", "{n} Kopien"), trn!(files, "{n} Datei", "{n} Dateien"))
}

/// „Diese behalten“: Aufnahme `ci` behalten und als Handauswahl markieren.
fn keep_by_hand(g: &mut DupGroup, ci: usize) {
    g.set_keep(ci);
    g.manual = true;
    g.reasons = vec![tr!("von Hand gewählt").into()];
    let partial = g.copies.iter().enumerate().filter(|(i, c)| *i != ci && !c.covered).count();
    if partial > 0 {
        g.reasons.push(trn!(partial, "{n} Aufnahme mit weiteren Dateien bleibt erhalten", "{n} Aufnahmen mit weiteren Dateien bleiben erhalten"));
    }
}

/// Handauswahl aus der vorigen Suche in die neuen Gruppen übernehmen: Gruppe, die die von
/// Hand behaltene Aufnahme enthält, behält sie wieder. Gibt die Zahl der übernommenen zurück.
fn restore_manual(old: &[DupGroup], new: &mut [DupGroup]) -> usize {
    let kept: std::collections::HashSet<String> = old.iter().filter(|g| g.manual).map(|g| g.copies[g.keep].key()).collect();
    let mut n = 0;
    if kept.is_empty() {
        return 0;
    }
    for g in new.iter_mut() {
        if let Some(ci) = g.copies.iter().position(|c| kept.contains(&c.key())) {
            keep_by_hand(g, ci);
            n += 1;
        }
    }
    n
}

fn mb(bytes: u64) -> String {
    fotocore::size_text(bytes)
}

impl App {
    /// Reiter geöffnet: beim ersten Mal gleich suchen.
    pub(super) fn open_dups(&mut self) {
        if self.dups.prefs.is_none() {
            self.dups.prefs = Some(Library::open_default().and_then(|lib| dups::preferred(&lib)).unwrap_or_default());
        }
        if matches!(self.dups.state, State::Idle) {
            self.start_dups_scan();
        }
    }

    fn start_dups_scan(&mut self) {
        if matches!(self.dups.state, State::Scanning { .. }) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Mutex::new(Progress::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p2, c2) = (progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let t = Instant::now();
            let res = Library::open_default().and_then(|lib| dups::find(&lib, &c2, |p| *p2.lock().unwrap() = p));
            match &res {
                Ok(g) => log::info!("Duplikate: {} Gruppen in {:.1} s", g.len(), t.elapsed().as_secs_f32()),
                Err(e) => log::warn!("Duplikate suchen: {e:#}"),
            }
            let _ = tx.send(res);
        });
        self.dups.error = None;
        self.dups.state = State::Scanning { rx, progress, cancel };
    }

    /// Löschrückfrage abgebrochen: nichts wird gelöscht, die Gruppen sind wieder frei.
    pub(super) fn dups_purge_cancelled(&mut self) {
        self.dups.applying.clear();
    }

    /// Nach dem Löschen: Liste neu aufbauen (die Prüfsummen sind zwischengespeichert).
    pub(super) fn dups_after_purge(&mut self) {
        if !self.dups.applying.is_empty() {
            let gone = std::mem::take(&mut self.dups.applying);
            self.dups.groups.retain(|g| !gone.contains(&g.key()));
            self.start_dups_scan();
        }
    }

    pub(super) fn poll_dups(&mut self, ctx: &egui::Context) {
        if let State::Scanning { rx, .. } = &self.dups.state {
            match rx.try_recv() {
                Ok(res) => {
                    match res {
                        Ok(mut g) => {
                            let kept = restore_manual(&self.dups.groups, &mut g);
                            if kept > 0 {
                                log::info!("Duplikate: {kept} Handauswahl(en) übernommen");
                            }
                            self.dups.groups = g;
                            self.dups.prefs = None;
                            self.dups.found_at = Some(chrono::Local::now().format("%H:%M").to_string());
                        }
                        Err(e) => self.dups.error = Some(format!("{e:#}")),
                    }
                    self.dups.state = State::Ready;
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(200)),
                Err(mpsc::TryRecvError::Disconnected) => self.dups.state = State::Ready,
            }
        }
        if self.dups.prefs.is_none() && self.mode == Mode::Duplicates {
            self.dups.prefs = Some(Library::open_default().and_then(|lib| dups::preferred(&lib)).unwrap_or_default());
        }
        if self.dups.prefs_open && self.mode == Mode::Duplicates {
            self.ui_dups_prefs(ctx);
        }
        self.run_dups_shots(ctx);
        // Stand der Vorberechnung, solange der Reiter offen ist (alle 10 s)
        if let Some(rx) = &self.dups.prepared_rx
            && let Ok(p) = rx.try_recv()
        {
            self.dups.prepared = Some(p);
            self.dups.prepared_rx = None;
        }
        if self.mode == Mode::Duplicates && self.dups.prepared_rx.is_none() && self.dups.prepared_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.dups.prepared_at = Some(Instant::now());
            let (tx, rx) = mpsc::channel();
            self.dups.prepared_rx = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                if let Ok(p) = Library::open_default().and_then(|lib| dups::prepared(&lib)) {
                    let _ = tx.send(p);
                    ctx.request_repaint();
                }
            });
        }
        if self.mode == Mode::Duplicates {
            ctx.request_repaint_after(Duration::from_secs(10));
        }
    }

    /// Sichtbare Gruppen (Filter, ohne eingeklappte Abschnitte) in der Reihenfolge der Abschnitte.
    fn dups_visible(&self) -> Vec<usize> {
        self.dups_rows().into_iter().filter_map(|r| if let Row::Group(g) = r { Some(g) } else { None }).collect()
    }

    /// Sichere Gruppen unter `idx` (siehe [`DupGroup::is_safe`]) – auch solche, in denen die
    /// bessere Fassung in den bevorzugten Ordner kommt ([`DupGroup::safe_upgrade`]).
    fn dups_safe(&self, idx: &[usize]) -> Vec<usize> {
        let prefs = self.dups.prefs.clone().unwrap_or_default();
        idx.iter().copied().filter(|&i| self.dups.groups[i].is_safe(&prefs) || self.dups.groups[i].safe_upgrade(&prefs).is_some()).collect()
    }

    fn dups_rows(&self) -> Vec<Row> {
        let prefs = self.dups.prefs.clone().unwrap_or_default();
        let visible = self.dups.groups.iter().enumerate().filter(|(_, g)| matches_filter(g, &self.dups.filter));
        let mut rows = Vec::new();
        if self.dups.by_folders {
            // Gruppen mit denselben Ordnern zusammen, größte Abschnitte zuerst
            let mut sections: Vec<(Vec<PathBuf>, Vec<usize>)> = Vec::new();
            let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for (gi, g) in visible {
                let folders = g.folders();
                let key = folders.iter().map(|f| f.to_string_lossy().to_lowercase()).collect::<Vec<_>>().join("|");
                let i = *index.entry(key).or_insert_with(|| {
                    sections.push((folders, Vec::new()));
                    sections.len() - 1
                });
                sections[i].1.push(gi);
            }
            sections.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
            for (folders, members) in sections {
                let star = |f: &PathBuf| if dups::preferred_rank(&prefs, f).is_some() { "★ " } else { "" };
                let title = folders.iter().map(|f| format!("{}{}", star(f), short_path(f, 3))).collect::<Vec<_>>().join("  ·  ");
                let tip = folders.iter().map(|f| format!("{}{}", star(f), f.display())).collect::<Vec<_>>().join("\n");
                let key = format!("f:{}", folders.iter().map(|f| f.to_string_lossy().to_lowercase()).collect::<Vec<_>>().join("|"));
                self.push_section(&mut rows, key, title, tip, members);
            }
            return rows;
        }
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); prefs.len() + 1];
        for (gi, g) in visible {
            let r = dups::preferred_rank(&prefs, &g.copies[g.keep].folder).unwrap_or(prefs.len());
            buckets[r].push(gi);
        }
        for (r, b) in buckets.into_iter().enumerate() {
            if b.is_empty() {
                continue;
            }
            if !prefs.is_empty() {
                let (title, tip) = match prefs.get(r) {
                    Some(p) => (format!("★ {}", p.display()), tr!("Behaltene Aufnahmen liegen in diesem bevorzugten Ordner").to_string()),
                    None => (tr!("Ohne bevorzugten Ordner").to_string(), tr!("Die behaltene Aufnahme liegt in keinem bevorzugten Ordner").to_string()),
                };
                let key = format!("p:{}", prefs.get(r).map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default());
                self.push_section(&mut rows, key, title, tip, b);
            } else {
                rows.extend(b.into_iter().map(Row::Group));
            }
        }
        rows
    }

    /// Abschnittskopf und – wenn nicht eingeklappt – seine Gruppen anhängen.
    fn push_section(&self, rows: &mut Vec<Row>, key: String, title: String, tip: String, members: Vec<usize>) {
        let collapsed = self.dups.collapsed.contains(&key);
        if !collapsed {
            rows.extend(std::iter::once(Row::Head { key, title, tip, members: members.clone(), collapsed }).chain(members.into_iter().map(Row::Group)));
        } else {
            rows.push(Row::Head { key, title, tip, members, collapsed });
        }
    }

    /// Schlüssel aller Abschnitte (ohne Rücksicht aufs Einklappen).
    fn dups_section_keys(&self) -> Vec<String> {
        self.dups_rows().into_iter().filter_map(|r| if let Row::Head { key, .. } = r { Some(key) } else { None }).collect()
    }

    pub(super) fn ui_dups(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect().shrink(space::M);
        ui.scope_builder(UiBuilder::new().max_rect(full), |ui| {
            self.ui_dups_header(ui);
            ui.add_space(space::S);
            match &self.dups.state {
                State::Idle => {}
                State::Scanning { progress, .. } if self.dups.groups.is_empty() => {
                    let _ = progress;
                }
                _ => {
                    if self.dups.groups.is_empty() {
                        if self.dups.error.is_none() {
                            ui.add_space(space::XL);
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new(tr!("Keine doppelten Fotos gefunden")).font(st::semibold(font::HEADING)).color(st::MUTED));
                            });
                        }
                    } else {
                        self.ui_dups_list(ui);
                    }
                }
            }
        });
    }

    fn ui_dups_header(&mut self, ui: &mut egui::Ui) {
        let mut scan = false;
        let mut apply_all = false;
        let mut apply_safe = false;
        let visible = self.dups_visible();
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Duplikate")).font(st::semibold(font::TITLE)));
            ui.add_space(space::M);
            match &self.dups.state {
                State::Scanning { progress, cancel, .. } => {
                    let p = progress.lock().unwrap().clone();
                    let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else { 0.0 };
                    let text = if p.total > 0 { format!("{} {} / {}", i18n::t(p.phase), p.done, p.total) } else { format!("{} …", i18n::t(p.phase)) };
                    ui.add(egui::ProgressBar::new(frac).desired_width(360.0).text(text).animate(p.total == 0));
                    if ui.button(tr!("Abbrechen")).clicked() {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                _ => {
                    let groups: Vec<&DupGroup> = visible.iter().map(|&i| &self.dups.groups[i]).collect();
                    if !self.dups.groups.is_empty() {
                        let copies: usize = groups.iter().map(|g| g.removable().count()).sum();
                        let bytes: u64 = groups.iter().map(|g| g.savable_bytes()).sum();
                        let total = self.dups.groups.len();
                        let groups_text = if groups.len() < total {
                            trn!(total, "{shown} von {n} Gruppe", "{shown} von {n} Gruppen", shown = groups.len())
                        } else {
                            trn!(total, "{n} Gruppe", "{n} Gruppen")
                        };
                        ui.label(
                            RichText::new(tr!(
                                "{groups} · {copies} · {size} frei",
                                groups = groups_text,
                                copies = trn!(copies, "{n} löschbare Kopie", "{n} löschbare Kopien"),
                                size = mb(bytes)
                            ))
                            .font(st::body(font::BODY))
                            .color(st::MUTED),
                        );
                    }
                    if let Some(t) = &self.dups.found_at {
                        ui.label(RichText::new(tr!("gesucht um {t}", t)).color(st::FAINT));
                    }
                    if let Some(p) = self.dups.prepared.filter(|p| p.total > 0) {
                        let text = if p.ready >= p.total {
                            tr!("Prüfsummen und Bildvergleich vollständig – die Suche geht schnell").to_string()
                        } else {
                            tr!(
                                "Prüfsummen und Bildvergleich im Hintergrund: {ready} von {total} ({pct} %)",
                                ready = p.ready,
                                total = p.total,
                                pct = format!("{:.0}", p.ready as f32 * 100.0 / p.total as f32)
                            )
                        };
                        ui.label(RichText::new(text).color(st::FAINT)).on_hover_text(
                            tr!("fotoSync (oder fotoLib, solange es offen ist) berechnet Prüfsummen und Fingerabdrücke des Bildinhalts ständig im Hintergrund vor – die Suche selbst liest dann nur noch neue Dateien."),
                        );
                    }
                    if let Some(e) = &self.dups.error {
                        ui.label(RichText::new(e).color(st::REJECT));
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                let prefs = self.dups.prefs.clone().unwrap_or_default();
                let busy = matches!(self.dups.state, State::Scanning { .. }) || self.purge_job.is_some();
                let all = delete_counts(&self.dups.groups, &visible, Some(&prefs));
                let all_label = if visible.len() < self.dups.groups.len() {
                    tr!("Angezeigte Vorschläge übernehmen ({count}) …", count = count_label(all))
                } else {
                    tr!("Alle Vorschläge übernehmen ({count}) …", count = count_label(all))
                };
                if ui
                    .add_enabled(!busy && all.0 > 0, egui::Button::new(RichText::new(all_label).color(st::REJECT)))
                    .on_hover_text(tr!("Alle löschbaren Kopien der angezeigten Gruppen in den Papierkorb – vorher wird gefragt"))
                    .clicked()
                {
                    apply_all = true;
                }
                let safe = delete_counts(&self.dups.groups, &self.dups_safe(&visible), Some(&prefs));
                if ui
                    .add_enabled(!busy && safe.0 > 0, egui::Button::new(tr!("Sichere übernehmen ({count}) …", count = count_label(safe))))
                    .on_hover_text(i18n::t(SAFE_TIP))
                    .clicked()
                {
                    apply_safe = true;
                }
                let label = if matches!(self.dups.state, State::Idle) { tr!("Duplikate suchen") } else { tr!("Neu suchen") };
                if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                    scan = true;
                }
                let np = self.dups.prefs.as_ref().map_or(0, Vec::len);
                if ui
                    .button(tr!("★ Bevorzugte Ordner ({np}) …", np))
                    .on_hover_text(tr!("Aufnahmen in diesen Ordnern werden bevorzugt behalten. Markieren über „★ Ordner“ an einer Aufnahme."))
                    .clicked()
                {
                    self.dups.prefs_open = true;
                }
            });
        });
        ui.label(
            RichText::new(tr!(
                "Gleich heißt byte-gleich oder – mit „≈“ markiert – gleiches Bild in einer anderen Datei. Vorgeschlagen wird je Gruppe die Aufnahme mit der höchsten Auflösung, im Ordner mit Ereignis, in einem bevorzugten Ordner, mit allen Formaten, im Originalordner und mit Namensschema; \
                 gelöscht werden nur Kopien, deren Dateien in der behaltenen liegen – fehlende Formate wandern vorher dorthin. Bewertung und Alben werden übernommen, \
                 Personen und Stichwörter der gelöschten Kopien nicht."
            ))
            .color(st::FAINT),
        );
        if !self.dups.groups.is_empty() {
            ui.add_space(space::XS);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Gruppieren:")).color(st::MUTED));
                let opts = [
                    (tr!("Nach Ordnern"), tr!("Duplikate mit denselben Ordnern stehen zusammen und lassen sich gesamt übernehmen")),
                    (tr!("Nach bevorzugtem Ordner"), tr!("Abschnitte nach dem bevorzugten Ordner der behaltenen Aufnahme")),
                ];
                if let Some(i) = st::segmented(ui, &opts, if self.dups.by_folders { 0 } else { 1 }) {
                    self.dups.by_folders = i == 0;
                }
                ui.add_space(space::M);
                ui.add(
                    fotocore::ui_kit::text_field(&mut self.dups.filter)
                        .hint_text(tr!("Nach Ordner filtern …"))
                        .desired_width(420.0),
                )
                .on_hover_text(tr!("Nur Duplikate zeigen, von denen mindestens eine Aufnahme in diesem Ordner (oder darunter) liegt. Ein Teil des Pfads genügt, z. B. „2025\\06“."));
                if ui.button(tr!("Ordner wählen …")).clicked()
                    && let Some(f) = rfd::FileDialog::new().set_title(tr!("Duplikate in Ordner")).pick_folder()
                {
                    self.dups.filter = f.display().to_string();
                }
                if !self.dups.filter.is_empty() && ui.button(tr!("Alle zeigen")).clicked() {
                    self.dups.filter.clear();
                }
                ui.add_space(space::M);
                if ui.button(tr!("Alle einklappen")).on_hover_text(tr!("Alle Abschnitte zuklappen – eingeklappte zählen nicht zu den angezeigten Vorschlägen")).clicked() {
                    let keys = self.dups_section_keys();
                    self.dups.collapsed.extend(keys);
                }
                if !self.dups.collapsed.is_empty() && ui.button(tr!("Alle ausklappen")).clicked() {
                    self.dups.collapsed.clear();
                }
            });
        }
        if scan {
            self.start_dups_scan();
        }
        if apply_all {
            self.apply_dups(&visible, true);
        }
        if apply_safe {
            let safe = self.dups_safe(&visible);
            self.apply_dups(&safe, true);
        }
    }

    fn ui_dups_list(&mut self, ui: &mut egui::Ui) {
        let mut set_keep: Option<(usize, usize)> = None;
        let mut upgrade: Option<(usize, dups::Upgrade)> = None;
        let mut apply: Option<usize> = None;
        let mut ignore: Option<usize> = None;
        let mut pref_change: Option<Vec<PathBuf>> = None;
        let prefs = self.dups.prefs.clone().unwrap_or_default();
        let mut filter_to: Option<PathBuf> = None;
        let mut apply_set: Option<Vec<usize>> = None;
        let rows = self.dups_rows();
        if rows.is_empty() {
            ui.add_space(space::XL);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(tr!("Keine Duplikate in diesem Ordner")).font(st::semibold(font::HEADING)).color(st::MUTED));
            });
            return;
        }
        let mut toggle: Option<String> = None;
        let height = |r: &Row| if matches!(r, Row::Head { .. }) { HEAD } else { ROW };
        let total: f32 = rows.iter().map(height).sum();
        egui::ScrollArea::vertical().id_salt("dups-list").auto_shrink([false, false]).show_viewport(ui, |ui, vp| {
            ui.set_height(total);
            let origin = ui.max_rect().min;
            let width = ui.available_width();
            let mut y0 = 0.0;
            for row in &rows {
                let h = height(row);
                let y = y0;
                y0 += h;
                if y + h < vp.min.y || y > vp.max.y {
                    continue;
                }
                let gi = match row {
                    Row::Head { key, title, tip, members, collapsed } => {
                        let r = Rect::from_min_size(origin + Vec2::new(0.0, y), Vec2::new(width, h - space::XS));
                        // rechts: Abschnitt gesamt übernehmen (sichere bzw. alle)
                        const BUTTONS: f32 = 700.0;
                        let busy = self.purge_job.is_some() || self.purge_dialog.is_some();
                        let safe = self.dups_safe(members);
                        let all = delete_counts(&self.dups.groups, members, Some(&prefs));
                        let btns = Rect::from_min_max(Pos2::new(r.right() - BUTTONS, r.top()), r.right_bottom());
                        ui.scope_builder(UiBuilder::new().max_rect(btns).layout(Layout::right_to_left(egui::Align::Center)), |ui| {
                            if ui
                                .add_enabled(!busy && all.0 > 0, egui::Button::new(RichText::new(tr!("Alle übernehmen ({count}) …", count = count_label(all))).color(st::REJECT)))
                                .on_hover_text(tr!("Alle löschbaren Kopien dieses Abschnitts in den Papierkorb – vorher wird gefragt"))
                                .clicked()
                            {
                                apply_set = Some(members.clone());
                            }
                            let n_safe = delete_counts(&self.dups.groups, &safe, Some(&prefs));
                            if ui.add_enabled(!busy && n_safe.0 > 0, egui::Button::new(tr!("Sichere übernehmen ({count}) …", count = count_label(n_safe)))).on_hover_text(i18n::t(SAFE_TIP)).clicked() {
                                apply_set = Some(safe.clone());
                            }
                        });
                        // links: Pfeil, Anzahl und Ordner (gekürzt, volle Pfade im Tooltip);
                        // Klick klappt den Abschnitt ein bzw. aus
                        let text = Rect::from_min_max(r.left_top(), Pos2::new(r.right() - BUTTONS - space::M, r.bottom()));
                        let resp = ui.interact(text, ui.scope_id().with(("dup-head", key.as_str())), Sense::click());
                        let col = if resp.hovered() { st::TEXT } else { st::MUTED };
                        // Pfeil gezeichnet (nicht jede Schrift hat ▸/▾)
                        let c = Pos2::new(text.left() + 9.0, text.center().y);
                        let a = 5.0;
                        let pts = if *collapsed {
                            vec![c + Vec2::new(-a * 0.6, -a), c + Vec2::new(a * 0.8, 0.0), c + Vec2::new(-a * 0.6, a)]
                        } else {
                            vec![c + Vec2::new(-a, -a * 0.6), c + Vec2::new(a, -a * 0.6), c + Vec2::new(0.0, a * 0.8)]
                        };
                        ui.painter().add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
                        let label_rect = Rect::from_min_max(Pos2::new(text.left() + 24.0, text.top()), text.right_bottom());
                        ui.scope_builder(UiBuilder::new().max_rect(label_rect).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
                            let n = members.len();
                            let count = trn!(n, "{n} Gruppe", "{n} Gruppen");
                            ui.label(RichText::new(count).font(st::body(font::BODY)).color(st::MUTED));
                            ui.add(egui::Label::new(RichText::new(title).font(st::semibold(font::HEADING)).color(st::RATING)).truncate().selectable(false));
                        });
                        let hint = if *collapsed { tr!("Klick: ausklappen") } else { tr!("Klick: einklappen – eingeklappte Abschnitte zählen nicht zu den angezeigten Vorschlägen") };
                        if resp.on_hover_text(format!("{tip}\n\n{hint}")).clicked() {
                            toggle = Some(key.clone());
                        }
                        continue;
                    }
                    Row::Group(gi) => *gi,
                };
                let rect = Rect::from_min_size(origin + Vec2::new(0.0, y), Vec2::new(width, ROW - space::S));
                ui.painter().rect_filled(rect, radius::MEDIUM, st::SURFACE);
                let inner = rect.shrink(space::S);
                // Kopfzeile
                let g = &self.dups.groups[gi];
                let mut parts: Vec<String> = Vec::new();
                if g.is_similar() {
                    parts.push(tr!("≈ Gleiches Bild, andere Datei").to_string());
                }
                parts.push(trn!(g.copies.len(), "{n} Aufnahme", "{n} Aufnahmen"));
                if let Some(r) = g.reasons.first() {
                    parts.push(tr!("behalten: {r}", r));
                }
                parts.extend(g.reasons.iter().skip(1).cloned());
                let head = parts.join(" · ");
                let savable = g.savable_bytes();
                let removable = g.removable().count();
                let applying = self.dups.applying.contains(&g.key());
                ui.painter().text(inner.left_top(), Align2::LEFT_TOP, head, st::body(font::BODY), st::TEXT);
                let btn_rect = Rect::from_min_max(Pos2::new(inner.right() - 560.0, inner.top() - 2.0), Pos2::new(inner.right(), inner.top() + 24.0));
                ui.scope_builder(UiBuilder::new().max_rect(btn_rect).layout(Layout::right_to_left(egui::Align::Center)), |ui| {
                    let safe_up = g.safe_upgrade(&prefs);
                    let (label, tip, can) = match &safe_up {
                        Some(up) => {
                            let freed: u64 = up.removed().iter().filter_map(|p| g.copies.iter().flat_map(|c| &c.files).find(|f| &f.0 == p)).map(|f| f.1).sum();
                            (
                                tr!("Bessere Fassung in ★-Ordner ({size} frei)", size = mb(freed)),
                                tr!("Die bessere Fassung kommt in den bevorzugten Ordner und behält dort Namen und XMP; die schlechtere Datei und der Rest der anderen Kopie kommen in den Papierkorb (mit Rückfrage)"),
                                true,
                            )
                        }
                        None if removable == 0 => (tr!("Nichts zu löschen").to_string(), "", false),
                        None => (
                            tr!("{count} löschen ({size})", count = count_label(delete_counts(&self.dups.groups, &[gi], None)), size = mb(savable)),
                            tr!("Kopien dieser Gruppe in den Papierkorb (mit Rückfrage)"),
                            true,
                        ),
                    };
                    if ui
                        .add_enabled(can && !applying && self.purge_job.is_none(), egui::Button::new(RichText::new(label).color(st::REJECT)))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        apply = Some(gi);
                    }
                    if ui.button(tr!("Ignorieren")).on_hover_text(tr!("Diese Gruppe künftig nicht mehr anzeigen")).clicked() {
                        ignore = Some(gi);
                    }
                });
                // Karten
                let top = inner.top() + 30.0;
                let g = self.dups.groups[gi].clone();
                let safe_up = g.safe_upgrade(&prefs);
                let fits = ((inner.width() + space::S) / (CARD + space::S)).floor().max(1.0) as usize;
                for (ci, c) in g.copies.iter().enumerate().take(fits) {
                    let card = Rect::from_min_size(Pos2::new(inner.left() + ci as f32 * (CARD + space::S), top), Vec2::new(CARD, inner.bottom() - top));
                    let keep = ci == g.keep;
                    let (status, col) = if safe_up.as_ref().is_some_and(|u| u.to == ci) {
                        (tr!("Bekommt bessere Fassung"), st::PICK)
                    } else if safe_up.as_ref().is_some_and(|u| u.from == ci) {
                        (tr!("Kommt in ★-Ordner"), st::INFO)
                    } else if keep {
                        (tr!("Behalten"), st::PICK)
                    } else if c.covered {
                        (tr!("Löschen"), st::REJECT)
                    } else {
                        (tr!("Bleibt – weitere Dateien"), st::WARNING)
                    };
                    ui.painter().rect_filled(card, radius::SMALL, if keep { st::SURFACE_ACTIVE } else { st::PANEL });
                    let img = Rect::from_min_size(card.left_top() + Vec2::splat(6.0), Vec2::splat(THUMB));
                    let files: Vec<PathBuf> = c.files.iter().map(|f| f.0.clone()).collect();
                    self.resort_thumb(ui, display_file(&files), img);
                    let r = ui.interact(img, ui.scope_id().with(("dup-thumb", gi, ci)), Sense::click());
                    if r.double_clicked() {
                        if let Some(p) = display_file(&files) {
                            let _ = fotocore::os::open(p);
                        }
                    } else if r.clicked() {
                        let _ = fotocore::os::reveal(c.primary());
                    }
                    r.on_hover_text(format!("{}\n{}", c.folder.join(&c.stem).display(), tr!("Klick: im Explorer zeigen · Doppelklick: öffnen")));
                    let tx = img.right() + space::S;
                    let w = card.right() - tx - 6.0;
                    let p = ui.painter_at(Rect::from_min_max(Pos2::new(tx, card.top()), card.right_bottom()));
                    let mut y = card.top() + 6.0;
                    let chip = st::chip(&p, Pos2::new(tx, y), Align2::LEFT_TOP, status, col, st::semibold(font::CAPTION));
                    y = chip.bottom() + 6.0;
                    // höchstens zwei Zeilen, sonst überdeckt ein langer Name die Zeilen darunter
                    let mut job = egui::text::LayoutJob::single_section(
                        short_path(&c.folder.join(&c.stem), 3),
                        egui::TextFormat { font_id: st::body(font::BODY), color: st::TEXT, ..Default::default() },
                    );
                    job.wrap = egui::text::TextWrapping { max_width: w, max_rows: 2, break_anywhere: true, overflow_character: Some('…') };
                    let path = ui.painter().layout_job(job);
                    let ph = path.size().y;
                    p.galley(Pos2::new(tx, y), path, st::TEXT);
                    y += ph + 4.0;
                    let mut lines: Vec<(String, egui::Color32)> = Vec::new();
                    let rank = dups::preferred_rank(&prefs, &c.folder);
                    let moving = g.transfers_from(ci);
                    if g.resaved(ci) {
                        lines.push((tr!("≈ gleiches Bild, andere Datei").to_string(), st::WARNING));
                    }
                    if !moving.is_empty() {
                        let e: Vec<String> = moving.iter().map(|t| fotocore::group::ext_label(&t.0)).collect();
                        lines.push((tr!("{formats} → behaltene Aufnahme", formats = e.join(" + ")), st::PICK));
                    }
                    if let Some(r) = rank {
                        let text = if prefs.len() > 1 { tr!("★ bevorzugter Ordner (Rang {rank})", rank = r + 1) } else { tr!("★ bevorzugter Ordner").to_string() };
                        lines.push((text, st::RATING));
                    }
                    let dims = c.dims.map(|(w, h)| format!(" · {w}×{h}")).unwrap_or_default();
                    lines.push((format!("{} · {}{dims}", c.formats(), mb(c.bytes())), st::MUTED));
                    if let Some(t) = &c.taken {
                        lines.push((t.replace('T', " "), st::MUTED));
                    }
                    if c.rating > 0 || c.pick == 3 {
                        lines.push((format!("{}{}", st::stars(c.rating), if c.pick == 3 { "  ✔ Pick" } else { "" }), st::RATING));
                    }
                    if !c.persons.is_empty() {
                        lines.push((format!("👤 {}", c.persons.join(", ")), st::MUTED));
                    }
                    if !c.albums.is_empty() {
                        lines.push((tr!("Alben: {albums}", albums = c.albums.join(", ")), st::MUTED));
                    }
                    if c.keywords > 0 {
                        lines.push((trn!(c.keywords, "{n} Stichwort", "{n} Stichwörter"), st::MUTED));
                    }
                    // bessere Fassung einer anderen Kopie hierher holen (eigene Zeile über den Knöpfen)
                    let up = if applying || self.purge_job.is_some() { None } else { dups::upgrade_for(&g, ci) };
                    let lines_end = card.bottom() - if up.is_some() { 76.0 } else { 46.0 };
                    for (text, color) in lines {
                        if y > lines_end {
                            break;
                        }
                        let gal = ui.painter().layout(text, FontId::proportional(font::CAPTION + 0.5), color, w);
                        let h = gal.size().y.min(34.0);
                        p.galley(Pos2::new(tx, y), gal, color);
                        y += h + 2.0;
                    }
                    if let Some(up) = up {
                        let src = &g.copies[up.from];
                        let dims = |c: &dups::Copy| c.dims.map(|(w, h)| format!("{w}×{h}, ")).unwrap_or_default();
                        let tip = tr!(
                            "Ersetzt hier {formats} durch die bessere Fassung aus {source} ({source_info} statt {own_info}).\n\
                             Die bessere Datei bekommt den Namen von hier; Ordner, XMP, Personen und Stichwörter von hier bleiben, \
                             Bewertung und Alben der anderen Kopie werden übernommen.\n\
                             Die schlechtere Datei und der Rest der anderen Kopie kommen in den Papierkorb (mit Rückfrage).",
                            formats = up.replace.iter().map(|r| fotocore::group::ext_label(&r.1)).collect::<Vec<_>>().join(" + "),
                            source = src.folder.join(&src.stem).display(),
                            source_info = format!("{}{}", dims(src), mb(src.bytes())),
                            own_info = format!("{}{}", dims(c), mb(c.bytes())),
                        );
                        let row = Rect::from_min_size(Pos2::new(tx, card.bottom() - 62.0), Vec2::new(w, 26.0));
                        ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
                            if ui.button(RichText::new(tr!("Bessere Fassung hierher")).color(st::PICK)).on_hover_text(tip).clicked() {
                                upgrade = Some((gi, up));
                            }
                        });
                    }
                    let bar = Rect::from_min_size(Pos2::new(tx, card.bottom() - 32.0), Vec2::new(w, 26.0));
                    ui.scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(egui::Align::Center)), |ui| {
                        if !keep && ui.button(tr!("Diese behalten")).clicked() {
                            set_keep = Some((gi, ci));
                        }
                        ui.menu_button(tr!("★ Ordner"), |ui| {
                            if let Some(r) = rank {
                                if ui.button(tr!("Nicht mehr bevorzugen: {folder}", folder = prefs[r].display())).clicked() {
                                    let mut v = prefs.clone();
                                    v.remove(r);
                                    pref_change = Some(v);
                                    ui.close();
                                }
                                ui.separator();
                            }
                            if ui.button(tr!("Nur Duplikate aus diesem Ordner zeigen")).clicked() {
                                filter_to = Some(c.folder.clone());
                                ui.close();
                            }
                            ui.separator();
                            ui.label(RichText::new(tr!("Bevorzugt behalten, was liegt in …")).color(st::MUTED));
                            for a in c.folder.ancestors().take(6) {
                                if a.parent().is_none() {
                                    break;
                                }
                                let known = prefs.iter().any(|p| p.to_string_lossy().eq_ignore_ascii_case(&a.to_string_lossy()));
                                if ui.add_enabled(!known, egui::Button::new(a.display().to_string())).clicked() {
                                    let mut v = prefs.clone();
                                    v.insert(0, a.to_path_buf());
                                    pref_change = Some(v);
                                    ui.close();
                                }
                            }
                        })
                        .response
                        .on_hover_text(tr!("Nur Duplikate aus diesem Ordner zeigen oder den Ordner (bzw. einen Elternordner) als bevorzugt markieren – Aufnahmen darin werden bei allen Duplikaten zuerst behalten"));
                    });
                }
                if g.copies.len() > fits {
                    ui.painter().text(
                        Pos2::new(inner.right(), inner.bottom()),
                        Align2::RIGHT_BOTTOM,
                        tr!("+ {n} weitere", n = g.copies.len() - fits),
                        st::body(font::CAPTION),
                        st::MUTED,
                    );
                }
            }
        });
        if let Some(k) = toggle
            && !self.dups.collapsed.remove(&k)
        {
            self.dups.collapsed.insert(k);
        }
        if let Some(v) = pref_change {
            self.dups_set_prefs(v);
        }
        if let Some(f) = filter_to {
            self.dups.filter = f.display().to_string();
        }
        if let Some((gi, ci)) = set_keep {
            keep_by_hand(&mut self.dups.groups[gi], ci);
        }
        if let Some((gi, up)) = upgrade {
            self.ask_dups_upgrade(gi, up);
        }
        if let Some(gi) = apply {
            self.apply_dups(&[gi], true);
        }
        if let Some(set) = apply_set {
            self.apply_dups(&set, true);
        }
        if let Some(gi) = ignore {
            match Library::open_default().and_then(|lib| dups::ignore(&lib, &self.dups.groups[gi])) {
                Ok(()) => {
                    self.dups.groups.remove(gi);
                }
                Err(e) => self.set_status(tr!("Ignorieren fehlgeschlagen: {e}", e = format!("{e:#}")), true),
            }
        }
    }

    /// Bevorzugte Ordner speichern und die Vorschläge (außer von Hand gewählten) neu bilden.
    fn dups_set_prefs(&mut self, v: Vec<PathBuf>) {
        match Library::open_default().and_then(|lib| dups::set_preferred(&lib, &v)) {
            Ok(()) => {
                for g in self.dups.groups.iter_mut().filter(|g| !g.manual) {
                    dups::suggest(g, &v);
                }
                self.dups.prefs = Some(v);
            }
            Err(e) => self.set_status(tr!("Bevorzugte Ordner speichern fehlgeschlagen: {e}", e = format!("{e:#}")), true),
        }
    }

    fn ui_dups_prefs(&mut self, ctx: &egui::Context) {
        let prefs = self.dups.prefs.clone().unwrap_or_default();
        let mut change: Option<Vec<PathBuf>> = None;
        let mut close = false;
        fotocore::ui_kit::dialog(ctx, "dups-prefs", 560.0, false, |ui| {
            ui.label(RichText::new(tr!("Bevorzugte Ordner")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(
                RichText::new(tr!(
                    "Bei Duplikaten wird die Aufnahme in einem dieser Ordner (oder darunter) behalten. Weiter oben = wichtiger. \
                     Fehlt ihr ein Format (z. B. RAW), wandert es vor dem Löschen aus der Kopie dorthin – es geht nie eine Datei verloren."
                ))
                .color(st::MUTED),
            );
            ui.add_space(space::M);
            if prefs.is_empty() {
                ui.label(RichText::new(tr!("Noch keine – an einer Aufnahme über „★ Ordner“ markieren.")).color(st::FAINT));
            }
            for (i, p) in prefs.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{}.", i + 1)).color(st::MUTED));
                    let w = (ui.available_width() - 70.0).max(80.0);
                    ui.allocate_ui(Vec2::new(w, 22.0), |ui| {
                        ui.add(egui::Label::new(p.display().to_string()).truncate()).on_hover_text(p.display().to_string());
                    });
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text(tr!("Nicht mehr bevorzugen")).clicked() {
                            let mut v = prefs.clone();
                            v.remove(i);
                            change = Some(v);
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("↑").small()).on_hover_text(tr!("Wichtiger")).clicked() {
                            let mut v = prefs.clone();
                            v.swap(i, i - 1);
                            change = Some(v);
                        }
                    });
                });
            }
            ui.add_space(space::M);
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                if ui.button(tr!("Ordner hinzufügen …")).clicked()
                    && let Some(f) = rfd::FileDialog::new().set_title(tr!("Bevorzugter Ordner")).pick_folder()
                    && !prefs.iter().any(|p| p == &f)
                {
                    let mut v = prefs.clone();
                    v.insert(0, f);
                    change = Some(v);
                }
            });
        });
        if let Some(v) = change {
            self.dups_set_prefs(v);
        }
        if close {
            self.dups.prefs_open = false;
        }
    }

    /// Bessere Fassung aus `up.from` an die Stelle der schlechteren in `up.to` holen: Rückfrage
    /// wie beim Löschen. Gelöscht werden die schlechteren Dateien, byte-gleiche Doppel und die
    /// Sidecars von `from`; die besseren Dateien wandern vorher (im Hintergrund) an ihren Platz.
    fn ask_dups_upgrade(&mut self, gi: usize, up: dups::Upgrade) {
        let Some(g) = self.dups.groups.get(gi).cloned() else { return };
        let (from, to) = (&g.copies[up.from], &g.copies[up.to]);
        let dims = |c: &dups::Copy| c.dims.map(|(w, h)| format!(" ({w}×{h})")).unwrap_or_default();
        let subtitle = tr!(
            "{target}{target_dims} wird durch die bessere Fassung aus {source}{source_dims} ersetzt und behält Namen, XMP, Personen und Stichwörter. Bewertung und Alben werden übernommen; die schlechtere Datei und der Rest der anderen Kopie kommen weg",
            target = short_path(&to.folder.join(&to.stem), 3),
            target_dims = dims(to),
            source = short_path(&from.folder.join(&from.stem), 3),
            source_dims = dims(from),
        );
        let item = upgrade_item(&g, &up);
        self.dups.applying = vec![g.key()].into_iter().collect();
        let embed = self.settings.embed_jpeg;
        let before: super::delete_marked::BeforePurge = Box::new(move |lib: &Library, items: &mut Vec<Item>, progress: &dyn Fn(usize, usize)| {
            progress(0, 1);
            items.clear();
            let mut notes = Vec::new();
            match run_upgrade(lib, &g, &up, embed) {
                Ok(it) => items.push(it),
                Err(n) => notes.push(n),
            }
            progress(1, 1);
            notes
        });
        self.ask_purge_items(vec![item], tr!("Bessere Fassung übernehmen?"), subtitle, Some(before));
    }

    /// Löschbare Kopien der Gruppen prüfen und den Löschdialog öffnen. `upgrade`: Liegt in
    /// einem bevorzugten Ordner die schlechtere Fassung, kommt stattdessen die bessere dorthin
    /// (siehe [`DupGroup::safe_upgrade`]) – so bei „Sichere übernehmen“ und „Alle übernehmen“.
    fn apply_dups(&mut self, idx: &[usize], upgrade: bool) {
        let prefs = self.dups.prefs.clone().unwrap_or_default();
        let lib = match Library::open_default() {
            Ok(l) => l,
            Err(e) => {
                self.set_status(tr!("Library öffnen fehlgeschlagen: {e}", e = format!("{e:#}")), true);
                return;
            }
        };
        let mut items = Vec::new();
        let mut groups = Vec::new();
        let mut upgrades: Vec<(DupGroup, dups::Upgrade)> = Vec::new();
        let mut changed = 0;
        for &gi in idx {
            let Some(g) = self.dups.groups.get(gi) else { continue };
            if upgrade && let Some(up) = g.safe_upgrade(&prefs) {
                items.push(upgrade_item(g, &up));
                upgrades.push((g.clone(), up));
                continue;
            }
            let mut any = false;
            for (ci, c) in g.removable() {
                if dups::still_covered(&lib.conn, g, ci) {
                    // ergänzte Formate wandern vorher zur behaltenen Aufnahme – nicht löschen
                    let media: Vec<PathBuf> = c.files.iter().map(|f| f.0.clone()).filter(|p| !g.transfers.iter().any(|t| &t.0 == p)).collect();
                    items.push(Item { folder: c.folder.clone(), stem: c.stem.clone(), media, sidecars: dups::sidecars(c), freed: 0 });
                    any = true;
                } else {
                    changed += 1;
                }
            }
            if any {
                groups.push(g.clone());
            }
        }
        if changed > 0 {
            self.set_status(
                trn!(
                    changed,
                    "{n} Kopie hat sich seit der Suche geändert und wird nicht gelöscht – bitte neu suchen",
                    "{n} Kopien haben sich seit der Suche geändert und werden nicht gelöscht – bitte neu suchen"
                ),
                true,
            );
        }
        if items.is_empty() {
            return;
        }
        let subtitle = if groups.is_empty() {
            tr!("Bessere Fassungen kommen in die bevorzugten Ordner").to_string()
        } else if groups.len() == 1 {
            let k = &groups[0].copies[groups[0].keep];
            tr!("Duplikate von {shot} – die behaltene Aufnahme bleibt und übernimmt Bewertung und Alben", shot = short_path(&k.folder.join(&k.stem), 3))
        } else {
            tr!("Doppelte Kopien aus {n} Gruppen – je Gruppe bleibt die vorgeschlagene Aufnahme und übernimmt Bewertung und Alben", n = groups.len())
        };
        let resaved: usize = groups.iter().map(|g| g.removable().filter(|(ci, _)| g.resaved(*ci)).count()).sum();
        let subtitle = if resaved > 0 {
            tr!("{subtitle}. Davon {n} nur dem Bild nach gleich (andere Datei, z. B. neu gespeichert)", subtitle, n = resaved)
        } else {
            subtitle
        };
        let subtitle = match upgrades.len() {
            0 => subtitle,
            n if !groups.is_empty() => trn!(
                n,
                "{subtitle}. In {n} Gruppe kommt die bessere Fassung in den bevorzugten Ordner und behält dort Namen und XMP; die schlechtere Datei kommt weg",
                "{subtitle}. In {n} Gruppen kommt die bessere Fassung in den bevorzugten Ordner und behält dort Namen und XMP; die schlechtere Datei kommt weg",
                subtitle
            ),
            n => trn!(
                n,
                "In {n} Gruppe kommt die bessere Fassung in den bevorzugten Ordner und behält dort Namen, XMP, Personen und Stichwörter; die schlechtere Datei und der Rest der anderen Kopie kommen weg, Bewertung und Alben werden übernommen",
                "In {n} Gruppen kommt die bessere Fassung in den bevorzugten Ordner und behält dort Namen, XMP, Personen und Stichwörter; die schlechtere Datei und der Rest der anderen Kopie kommen weg, Bewertung und Alben werden übernommen"
            ),
        };
        self.dups.applying = groups.iter().chain(upgrades.iter().map(|u| &u.0)).map(|g| g.key()).collect();
        let title = if groups.is_empty() { tr!("Bessere Fassungen übernehmen?") } else { tr!("Duplikate löschen?") };
        let embed = self.settings.embed_jpeg;
        let before: super::delete_marked::BeforePurge = Box::new(move |lib: &Library, items: &mut Vec<Item>, progress: &dyn Fn(usize, usize)| {
            // Die Suche vergleicht ggf. nur Stichproben: erst hier byte-gleich bestätigen.
            // Eine Gruppe mit einer nicht bestätigten Kopie bleibt ganz unangetastet.
            let mut notes = Vec::new();
            let total: usize = groups.iter().map(|g| g.removable().count()).sum::<usize>() + upgrades.len();
            let mut done = 0;
            let same = |it: &Item, c: &dups::Copy| it.stem.eq_ignore_ascii_case(&c.stem) && it.folder.to_string_lossy().eq_ignore_ascii_case(&c.folder.to_string_lossy());
            let mut groups = groups;
            groups.retain(|g| {
                let removable: Vec<usize> = g.removable().map(|(ci, _)| ci).collect();
                let mut ok = true;
                for ci in removable {
                    if ok && !dups::verify_before_delete(&lib.conn, g, ci) {
                        let c = &g.copies[ci];
                        log::warn!("Duplikat nicht bestätigt, bleibt erhalten: {}", c.folder.join(&c.stem).display());
                        let why = if g.resaved(ci) { tr!("zeigt nicht mehr dasselbe Bild wie die behaltene Aufnahme") } else { tr!("nicht byte-gleich mit der behaltenen Aufnahme") };
                        notes.push((c.folder.join(&c.stem), tr!("{why} – bleibt erhalten, bitte neu suchen", why)));
                        ok = false;
                    }
                    done += 1;
                    progress(done, total);
                }
                if !ok {
                    items.retain(|it| !g.copies.iter().any(|c| same(it, c)));
                }
                ok
            });
            // fehlende Formate zur behaltenen Aufnahme verschieben
            for g in &groups {
                for e in dups::apply_transfers(lib, g) {
                    log::warn!("Duplikate ergänzen: {e}");
                }
            }
            for g in &groups {
                match dups::merge_into_keep(lib, g) {
                    Ok(Some((rating, pick))) => {
                        let k = &g.copies[g.keep];
                        let exts: Vec<String> = k.files.iter().filter_map(|f| f.0.extension().map(|e| e.to_string_lossy().to_string())).collect();
                        let jpegs: Vec<PathBuf> = if embed { k.files.iter().map(|f| f.0.clone()).filter(|p| is_jpeg(p)).collect() } else { Vec::new() };
                        let labels = fotocore::xmp::Labels { rating, pick: fotocore::xmp::Pick::from_i64(pick), to_delete: false };
                        if let Err(e) = fotocore::rating::write(&k.folder, &k.stem, &exts, &jpegs, &labels, embed, Some(lib)) {
                            log::warn!("Bewertung übertragen {}: {e:#}", k.folder.join(&k.stem).display());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => log::warn!("Duplikate zusammenführen: {e:#}"),
                }
            }
            // bessere Fassungen in die bevorzugten Ordner; das Löschen erledigt danach den Rest
            for (g, up) in &upgrades {
                let from = &g.copies[up.from];
                let pos = items.iter().position(|it| same(it, from));
                match run_upgrade(lib, g, up, embed) {
                    Ok(it) => match pos {
                        Some(i) => items[i] = it,
                        None => items.push(it),
                    },
                    Err(n) => {
                        if let Some(i) = pos {
                            items.remove(i);
                        }
                        notes.push(n);
                    }
                }
                done += 1;
                progress(done, total);
            }
            notes
        });
        self.ask_purge_items(items, title, subtitle, Some(before));
    }

    fn run_dups_shots(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.dups.shots else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        if s.step == 0 {
            if s.at.elapsed() > Duration::from_millis(1500) {
                s.step = 1;
                s.at = Instant::now();
                self.mode = Mode::Duplicates;
                self.open_dups();
            }
            return;
        }
        if matches!(self.dups.state, State::Scanning { .. }) {
            s.at = Instant::now();
            return;
        }
        let wait = std::env::var("FOTORATING_DUPS_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000);
        let shot = |name: &str| {
            let path = s.dir.join(format!("{name}.png"));
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        };
        match s.step {
            1 if s.at.elapsed() > Duration::from_millis(wait) => {
                if let Some(pref) = std::env::var_os("FOTORATING_DUPS_PREF") {
                    // Testhilfe: Ordner bevorzugen, dann Liste und Verwaltungsdialog zeigen
                    self.dups_set_prefs(vec![PathBuf::from(pref)]);
                    self.dups.prefs_open = std::env::var_os("FOTORATING_DUPS_PREF_DIALOG").is_some();
                    // Testhilfe: ersten Abschnitt eingeklappt zeigen
                    if std::env::var_os("FOTORATING_DUPS_COLLAPSE").is_some()
                        && let Some(k) = self.dups_section_keys().into_iter().next()
                    {
                        self.dups.collapsed.insert(k);
                    }
                    let s = self.dups.shots.as_mut().unwrap();
                    s.step = 10;
                    s.at = Instant::now();
                    return;
                }
                shot("dups-1-liste");
                for g in &self.dups.groups {
                    log::info!(
                        "Duplikatgruppe: behalten {} ({}), löschbar {}",
                        g.copies[g.keep].folder.join(&g.copies[g.keep].stem).display(),
                        g.reasons.join("; "),
                        g.removable().map(|(_, c)| c.folder.join(&c.stem).display().to_string()).collect::<Vec<_>>().join(", ")
                    );
                }
                s.step = 2;
                s.at = Instant::now();
            }
            2 if s.at.elapsed() > Duration::from_millis(1500) => {
                let all: Vec<usize> = (0..self.dups.groups.len()).collect();
                self.apply_dups(&all, true);
                let s = self.dups.shots.as_mut().unwrap();
                s.step = 3;
                s.at = Instant::now();
            }
            3 if s.at.elapsed() > Duration::from_millis(1500) => {
                shot("dups-2-rueckfrage");
                s.step = 4;
                s.at = Instant::now();
            }
            10 if s.at.elapsed() > Duration::from_millis(1500) => {
                shot("dups-1-bevorzugt");
                for g in &self.dups.groups {
                    log::info!("Duplikatgruppe (bevorzugt): behalten {} ({})", g.copies[g.keep].folder.join(&g.copies[g.keep].stem).display(), g.reasons.join("; "));
                }
                s.step = 11;
                s.at = Instant::now();
            }
            // Testhilfe FOTORATING_DUPS_UPGRADE=1 (nur mit Test-Library!): erste angebotene
            // „Bessere Fassung hierher“ ausführen – Rückfrage zeigen, bestätigen, Ergebnis zeigen
            11 if s.at.elapsed() > Duration::from_millis(1500) && std::env::var_os("FOTORATING_DUPS_UPGRADE").is_some() => {
                // `=safe`: über „Sichere übernehmen“ (alle sicheren Gruppen) statt über den Kartenknopf
                let via_safe = std::env::var("FOTORATING_DUPS_UPGRADE").is_ok_and(|v| v == "safe");
                let found = self.dups.groups.iter().enumerate().find_map(|(gi, g)| (0..g.copies.len()).find_map(|ci| dups::upgrade_for(g, ci)).map(|u| (gi, u)));
                s.step = 12;
                s.at = Instant::now();
                if via_safe {
                    let all: Vec<usize> = (0..self.dups.groups.len()).collect();
                    let safe = self.dups_safe(&all);
                    self.apply_dups(&safe, true);
                } else {
                    match found {
                        Some((gi, up)) => self.ask_dups_upgrade(gi, up),
                        None => log::warn!("Testhilfe: keine bessere Fassung angeboten"),
                    }
                }
            }
            11 if s.at.elapsed() > Duration::from_millis(1500) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            12 if s.at.elapsed() > Duration::from_millis(1500) => {
                shot("dups-3-bessere-rueckfrage");
                s.step = 13;
                s.at = Instant::now();
            }
            13 if s.at.elapsed() > Duration::from_millis(1000) => {
                s.step = 14;
                s.at = Instant::now();
                self.start_purge(ctx);
            }
            14 if s.at.elapsed() > Duration::from_millis(6000) => {
                shot("dups-4-nach-tausch");
                s.step = 15;
                s.at = Instant::now();
            }
            15 if s.at.elapsed() > Duration::from_millis(1500) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            4 if s.at.elapsed() > Duration::from_millis(2500) => {
                // nichts löschen: Dialog schließen und beenden
                self.purge_dialog = None;
                self.dups.applying.clear();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            _ => {}
        }
    }
}

/// Eintrag für die Rückfrage beim Tausch: was wirklich verschwindet (schlechtere Dateien,
/// byte-gleiche Doppel und die Sidecars der anderen Kopie).
fn upgrade_item(g: &DupGroup, up: &dups::Upgrade) -> Item {
    let from = &g.copies[up.from];
    Item { folder: from.folder.clone(), stem: from.stem.clone(), media: up.removed(), sidecars: dups::sidecars(from), freed: 0 }
}

/// Tausch ausführen (vor dem Löschen, im Hintergrund) und Bewertung in die Sidecar der
/// Zielaufnahme schreiben. Liefert den Eintrag für das anschließende Löschen: verschobene
/// Dateien sind schon weg (zählen als entfernt), byte-gleiche Doppel und Sidecars folgen.
fn run_upgrade(lib: &Library, g: &DupGroup, up: &dups::Upgrade, embed: bool) -> Result<Item, (PathBuf, String)> {
    let mut counts = (0, 0);
    let mut remove = |files: &[PathBuf]| crate::purge::remove_files(files, &mut counts);
    let from = &g.copies[up.from];
    match dups::apply_upgrade(lib, g, up, &mut remove) {
        Ok((freed, rating)) => {
            let k = &g.copies[up.to];
            if let Some((rating, pick)) = rating {
                let exts: Vec<String> = k.files.iter().filter_map(|f| f.0.extension().map(|e| e.to_string_lossy().to_string())).collect();
                let jpegs: Vec<PathBuf> = if embed { k.files.iter().map(|f| f.0.clone()).filter(|p| is_jpeg(p)).collect() } else { Vec::new() };
                let labels = fotocore::xmp::Labels { rating, pick: fotocore::xmp::Pick::from_i64(pick), to_delete: false };
                if let Err(e) = fotocore::rating::write(&k.folder, &k.stem, &exts, &jpegs, &labels, embed, Some(lib)) {
                    log::warn!("Bewertung übertragen {}: {e:#}", k.folder.join(&k.stem).display());
                }
            }
            Ok(Item { folder: from.folder.clone(), stem: from.stem.clone(), media: from.files.iter().map(|f| f.0.clone()).collect(), sidecars: dups::sidecars(from), freed })
        }
        Err(e) => {
            log::warn!("Bessere Fassung übernehmen: {e:#}");
            Err((from.folder.join(&from.stem), format!("{e:#}")))
        }
    }
}

fn is_jpeg(p: &Path) -> bool {
    p.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "jpg" | "jpeg"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fotocore::dups::Copy;

    fn copy(folder: &str) -> Copy {
        Copy {
            folder: PathBuf::from(folder),
            stem: "A".into(),
            files: vec![(PathBuf::from(format!("{folder}/A.jpg")), 10, Some([1; 32]))],
            taken: None,
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims: None,
        }
    }

    fn group(folders: &[&str]) -> DupGroup {
        let mut g = DupGroup { copies: folders.iter().map(|f| copy(f)).collect(), keep: 0, reasons: vec![], manual: false, transfers: vec![], ..Default::default() };
        g.set_keep(0);
        g
    }

    #[test]
    fn manual_choice_survives_new_search() {
        let mut old = vec![group(&["D:/a", "D:/b"]), group(&["D:/x", "D:/y"])];
        keep_by_hand(&mut old[0], 1);
        // neue Suche: andere Reihenfolge, Gruppe um eine Kopie gewachsen
        let mut new = vec![group(&["D:/x", "D:/y"]), group(&["D:/c", "D:/a", "D:/B"])];
        assert_eq!(restore_manual(&old, &mut new), 1);
        assert!(new[1].manual);
        assert_eq!(new[1].copies[new[1].keep].folder, PathBuf::from("D:/B"));
        assert!(!new[0].manual);
    }
}
