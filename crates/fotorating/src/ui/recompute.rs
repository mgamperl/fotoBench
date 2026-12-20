//! „Bildqualität neu berechnen“ für die Auswahl, einen Ordner (samt Unterordnern) oder ein
//! Album (Kontextmenüs der Galerie, des Ordnerbaums und der Alben, MCP `recompute_quality`).
//!
//! Berechnet wird beides – die klassische Messung (Schärfe, Belichtung, Rauschen, Verwacklung,
//! Serien) und die KI-Bewertung (Qualität, Schärfe, Szene, Bildvektor): Der Qualitätsindikator
//! der Galerie mischt beide Werte, ein Eintrag „nur KI“ ließe den Indikator halb alt stehen.
//! Die klassische Messung kostet je Foto nur Sekundenbruchteile.
//!
//! Ablauf ([`fotocore::quality_redo`]): Ein Hilfs-Thread bestimmt die Aufnahmen, merkt sie
//! vor (die bisherigen Werte bleiben bis zur Neuberechnung sichtbar) und weckt beide
//! Hintergrundberechnungen; sie nehmen Vorgemerktes vor allem anderen. Derselbe Thread
//! beobachtet danach die Vormerkungen und meldet, welche Aufnahmen fertig sind – die Galerie
//! lädt deren Werte nach, die Statusleiste zeigt den Fortschritt. Ab [`ASK_FROM`] Aufnahmen
//! fragt fotoLib vorher nach. Vorher frischt der Hilfs-Thread die Dateien selbst auf: Größe,
//! Datum und EXIF in der Library neu einlesen und die Vorschauen verwerfen, damit Galerie
//! und Einzelbild eine geänderte Datei neu zeigen. Ist die KI-Bewertung ausgeschaltet, rechnet nur die klassische
//! Messung sofort; die KI-Vormerkungen bleiben stehen und kommen beim Einschalten zuerst dran.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Key, RichText};
use fotocore::library::Library;
use fotocore::quality_redo::{self as redo, Scope};
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

/// Ab so vielen Aufnahmen fragt fotoLib vor dem Neuberechnen nach (Ordner und Alben).
pub(super) const ASK_FROM: usize = 200;

type Key2 = (String, String);

/// Nachricht des Hilfs-Threads an die Oberfläche.
enum Msg {
    /// Aufnahmen des Umfangs bestimmt, Rückfrage nötig (noch nichts vorgemerkt)
    Resolved { label: String, items: Vec<Key2> },
    /// Dateien neu eingelesen, Vorschauen verworfen (Bilder neu laden)
    Refreshed(Vec<std::path::PathBuf>),
    /// Vorgemerkt und Berechnung angestoßen
    Queued(usize),
    /// Diese Aufnahmen sind (teilweise) fertig; offen: (klassisch, KI) der beobachteten
    Progress { changed: Vec<Key2>, open: (usize, usize) },
    /// Alles fertig (KI ggf. nur vorgemerkt, weil ausgeschaltet)
    Done,
    Error(String),
}

/// Ein laufender Auftrag „neu berechnen“.
pub(super) struct Recompute {
    label: String,
    rx: Receiver<Msg>,
    /// Beendet den Hilfs-Thread (z. B. beim Schließen)
    stop: Arc<AtomicBool>,
    total: usize,
    open: (usize, usize),
}

impl Drop for Recompute {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Rückfrage vor dem Vormerken vieler Aufnahmen.
pub(super) struct RecomputeAsk {
    label: String,
    items: Vec<Key2>,
}

impl App {
    /// Kontextmenü-Eintrag (Galerie, Ordner, Album); `scope` liefert Umfang und Bezeichnung.
    pub(super) fn recompute_button(&mut self, ui: &mut egui::Ui, text: &str, scope: impl FnOnce(&Self) -> (Scope, String)) {
        let tip = if self.settings.ai_quality {
            tr!("Klassische Messung (Schärfe, Belichtung, Rauschen, Verwacklung) und KI-Bewertung (Qualität, Schärfe, Szene) im Hintergrund neu berechnen – vorgemerkte Fotos kommen zuerst dran. Die bisherigen Werte bleiben bis dahin stehen.")
        } else {
            tr!("Klassische Messung (Schärfe, Belichtung, Rauschen, Verwacklung) neu berechnen. Die KI-Bewertung ist in den Einstellungen ausgeschaltet – sie wird vorgemerkt und beim Einschalten zuerst gerechnet.")
        };
        if ui.button(text).on_hover_text(tip).clicked() {
            let (s, label) = scope(self);
            self.recompute(s, label, false);
            ui.close();
        }
    }

    /// Neuberechnung für `scope` starten (`force_ask`: immer nachfragen – Screenshot-Hook).
    pub(super) fn recompute(&mut self, scope: Scope, label: String, force_ask: bool) {
        let ask = force_ask || !matches!(scope, Scope::Groups(_));
        let reveal = fotocore::hidden::revealed();
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (lb, stop2) = (label.clone(), stop.clone());
        let ai = self.ai.clone();
        let spawned = std::thread::Builder::new().name("quality-redo".into()).spawn(move || {
            let r = (|| -> anyhow::Result<Vec<Key2>> { redo::groups(&Library::open_default()?.conn, &scope, reveal) })();
            match r {
                Ok(items) if ask && (force_ask || items.len() >= ASK_FROM) => {
                    let _ = tx.send(Msg::Resolved { label: lb, items });
                }
                Ok(items) => run(items, &tx, &stop2, &ai),
                Err(e) => {
                    let _ = tx.send(Msg::Error(format!("{e:#}")));
                }
            }
        });
        if let Err(e) = spawned {
            self.set_status(tr!("Neu berechnen: {e}", e), true);
            return;
        }
        self.recomputes.push(Recompute { label, rx, stop, total: 0, open: (0, 0) });
    }

    /// Nach der Rückfrage: vormerken und berechnen.
    fn recompute_items(&mut self, label: String, items: Vec<Key2>) {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let ai = self.ai.clone();
        let total = items.len();
        if std::thread::Builder::new().name("quality-redo".into()).spawn(move || run(items, &tx, &stop2, &ai)).is_ok() {
            self.recomputes.push(Recompute { label, rx, stop, total, open: (total, total) });
        }
    }

    /// Jeden Frame: Meldungen der Hilfs-Threads verarbeiten, fertige Werte nachladen.
    pub(super) fn poll_recompute(&mut self, ctx: &egui::Context) {
        if self.recomputes.is_empty() {
            return;
        }
        let mut changed: HashSet<Key2> = HashSet::new();
        let mut refreshed: Vec<std::path::PathBuf> = Vec::new();
        let mut ask: Option<RecomputeAsk> = None;
        let mut status: Option<(String, bool)> = None;
        let ai_on = self.settings.ai_quality;
        self.recomputes.retain_mut(|r| {
            while let Ok(m) = r.rx.try_recv() {
                match m {
                    Msg::Resolved { label, items } => {
                        ask = Some(RecomputeAsk { label, items });
                        return false;
                    }
                    Msg::Refreshed(f) => refreshed.extend(f),
                    Msg::Queued(n) => {
                        r.total = n;
                        r.open = (n, n);
                        if n == 0 {
                            status = Some((tr!("{label}: keine Fotos zum Berechnen", label = r.label), false));
                            return false;
                        }
                        let more = if ai_on { "" } else { tr!(" – KI-Bewertung ist ausgeschaltet, nur die klassische Messung läuft") };
                        status = Some((tr!("{label}: {photos} vorgemerkt{more}", label = r.label, photos = photos(n), more), false));
                    }
                    Msg::Progress { changed: c, open } => {
                        r.open = open;
                        changed.extend(c);
                    }
                    Msg::Done => {
                        let more = if r.open.1 > 0 { tr!(" (KI-Bewertung folgt, sobald sie eingeschaltet ist)") } else { "" };
                        status = Some((tr!("{label}: Bildqualität von {photos} neu berechnet{more}", label = r.label, photos = photos(r.total), more), false));
                        return false;
                    }
                    Msg::Error(e) => {
                        status = Some((format!("{}: {e}", r.label), true));
                        return false;
                    }
                }
            }
            true
        });
        if !changed.is_empty() {
            self.series_index.get_mut().invalidate();
            for g in self.groups.iter_mut() {
                let folder = g.folder.to_string_lossy();
                if changed.contains(&(folder.to_lowercase(), g.stem.to_lowercase())) {
                    match fotocore::quality::load_one(&self.lib.conn, &folder, &g.stem) {
                        Ok(q) => g.quality = q,
                        Err(e) => log::warn!("Qualität nachladen {}: {e:#}", g.stem),
                    }
                }
            }
        }
        if !refreshed.is_empty() {
            for f in &refreshed {
                self.tex.forget(f);
                self.infos.remove(f);
            }
            self.reload_groups(None);
        }
        if let Some(a) = ask {
            self.recompute_ask = Some(a);
        }
        if let Some((t, err)) = status {
            self.set_status(t, err);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Statusleiste: laufende Neuberechnung (Text, Tooltip) oder `None`.
    pub(super) fn recompute_status(&self) -> Option<(String, String)> {
        let rs: Vec<&Recompute> = self.recomputes.iter().filter(|r| r.total > 0).collect();
        if rs.is_empty() {
            return None;
        }
        let total: usize = rs.iter().map(|r| r.total).sum();
        let ai_on = self.settings.ai_quality;
        // eine Aufnahme ist fertig, wenn beide Teile gerechnet sind (KI nur, wenn eingeschaltet)
        let open: usize = rs.iter().map(|r| if ai_on { r.open.0.max(r.open.1) } else { r.open.0 }).sum();
        let text = tr!("Neu berechnen {done} / {total}", done = total - open.min(total), total);
        let labels: Vec<&str> = rs.iter().map(|r| r.label.as_str()).collect();
        let mut tip = tr!(
            "Bildqualität neu berechnen: {labels}\nKlassisch noch {classic}, KI noch {ai}.",
            labels = labels.join(", "),
            classic = rs.iter().map(|r| r.open.0).sum::<usize>(),
            ai = rs.iter().map(|r| r.open.1).sum::<usize>()
        );
        if !ai_on {
            tip += tr!("\nDie KI-Bewertung ist ausgeschaltet (⚙ Einstellungen) – sie bleibt vorgemerkt.");
        }
        Some((text, tip))
    }

    /// Rückfrage bei vielen Aufnahmen.
    pub(super) fn ui_recompute_ask(&mut self, ctx: &egui::Context) {
        let Some(a) = &self.recompute_ask else { return };
        let n = a.items.len();
        let ai = self.ai.progress();
        let mut action = 0; // 1 = berechnen, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "recompute-ask", 480.0, false, |ui| {
            ui.label(RichText::new(tr!("Bildqualität neu berechnen?")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(&a.label).color(st::MUTED));
            ui.add_space(space::M);
            ui.label(tr!("{photos} werden zur Neuberechnung vorgemerkt: klassische Messung und KI-Bewertung. Sie kommen vor allen anderen dran; die bisherigen Werte bleiben bis dahin stehen.", photos = photos(n)));
            ui.add_space(space::XS);
            if self.settings.ai_quality {
                if ai.secs_per_photo > 0.0 {
                    let min = (n as f32 * ai.secs_per_photo / 60.0).ceil().max(1.0);
                    ui.label(RichText::new(tr!("Die KI braucht dafür etwa {min} Minuten (im Hintergrund, mit niedriger Priorität).", min = format!("{min:.0}"))).color(st::MUTED));
                } else {
                    ui.label(RichText::new(tr!("Die KI rechnet im Hintergrund mit niedriger Priorität; das kann bei vielen Fotos eine Weile dauern.")).color(st::MUTED));
                }
            } else {
                ui.label(RichText::new(tr!("Die KI-Bewertung ist in den Einstellungen ausgeschaltet: Jetzt läuft nur die klassische Messung, die KI-Werte folgen beim Einschalten.")).color(st::WARNING));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("Neu berechnen")).strong()).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.confirm_recompute(),
            2 => self.recompute_ask = None,
            _ => {}
        }
    }

    /// Rückfrage bestätigen (auch für den Screenshot-Hook).
    pub(super) fn confirm_recompute(&mut self) {
        if let Some(a) = self.recompute_ask.take() {
            self.recompute_items(a.label, a.items);
        }
    }

    /// Läuft gerade eine Neuberechnung oder steht die Rückfrage offen?
    pub(super) fn recompute_busy(&self) -> bool {
        !self.recomputes.is_empty() || self.recompute_ask.is_some()
    }

    /// Für MCP: Umfang bestimmen und gleich vormerken (ohne Rückfrage, ohne Ausgeblendetes).
    /// Gibt die Zahl der vorgemerkten Aufnahmen zurück.
    pub(super) fn recompute_now(&mut self, scope: Scope, label: String) -> anyhow::Result<usize> {
        let items = redo::groups(&self.lib.conn, &scope, false)?;
        let n = items.len();
        if n > 0 {
            self.recompute_items(label, items);
        }
        Ok(n)
    }
}

fn photos(n: usize) -> String {
    trn!(n, "{n} Foto", "{n} Fotos", n = fotocore::count_text(n as u64))
}

/// Hilfs-Thread: vormerken, anstoßen, beobachten bis fertig.
/// Dateien der Aufnahmen auffrischen: Library-Eintrag (Größe, Datum, EXIF) neu einlesen und
/// die Vorschauen aus dem Cache löschen, damit sie neu entstehen. Gibt die Dateien zurück.
fn refresh_files(lib: &Library, items: &[Key2]) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(mut st) = lib.conn.prepare("SELECT path FROM files WHERE folder = ?1 COLLATE NOCASE AND stem = ?2 COLLATE NOCASE") else { return out };
    for (folder, stem) in items {
        let paths: Vec<String> = st.query_map([folder, stem], |r| r.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default();
        for p in paths {
            let path = std::path::PathBuf::from(p);
            if !path.exists() {
                continue;
            }
            let meta = fotocore::meta::read(&path, false);
            // Originalname der Karte bleibt ("" = unverändert)
            if let Err(e) = lib.upsert_file(&path, &meta, "", None) {
                log::warn!("{} neu einlesen: {e:#}", path.display());
            }
            let _ = lib.conn.execute("UPDATE files SET preview_state = 'pending', screen_state = 'pending' WHERE path = ?1", [path.to_string_lossy()]);
            let (t, s) = fotocore::preview::preview_paths(&path);
            let _ = std::fs::remove_file(t);
            let _ = std::fs::remove_file(s);
            out.push(path);
        }
    }
    log::info!("Neu berechnen: {} Dateien neu eingelesen, Vorschauen verworfen", out.len());
    out
}

fn run(items: Vec<Key2>, tx: &Sender<Msg>, stop: &AtomicBool, ai: &fotofaces::quality::Shared) {
    let lib = match Library::open_default() {
        Ok(l) => l,
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("{e:#}")));
            return;
        }
    };
    let files = refresh_files(&lib, &items);
    if tx.send(Msg::Refreshed(files)).is_err() {
        return;
    }
    if let Err(e) = redo::queue(&lib.conn, &items, true, true) {
        let _ = tx.send(Msg::Error(format!("{e:#}")));
        return;
    }
    log::info!("Bildqualität neu berechnen: {} Aufnahmen vorgemerkt", items.len());
    fotocore::quality::wake();
    ai.wake();
    if tx.send(Msg::Queued(items.len())).is_err() || items.is_empty() {
        return;
    }
    // beobachten: Zustand je Aufnahme (klassisch offen, KI offen)
    let mut state: HashMap<Key2, (bool, bool)> = items.into_iter().map(|(f, s)| ((f.to_lowercase(), s.to_lowercase()), (true, true))).collect();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1500));
        let now = match redo::open_map(&lib.conn) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("Neu berechnen beobachten: {e:#}");
                continue;
            }
        };
        let mut changed = Vec::new();
        let mut open = (0, 0);
        for (k, v) in state.iter_mut() {
            let n = now.get(k).copied().unwrap_or((false, false));
            if n != *v {
                *v = n;
                changed.push(k.clone());
            }
            open.0 += n.0 as usize;
            open.1 += n.1 as usize;
        }
        if !changed.is_empty() && tx.send(Msg::Progress { changed, open }).is_err() {
            return;
        }
        let ai_on = ai.enabled.load(Ordering::Relaxed);
        if open.0 == 0 && (open.1 == 0 || !ai_on) {
            let _ = tx.send(Msg::Done);
            return;
        }
    }
}
