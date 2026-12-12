//! Reiter „Backup“ im Einstellungsfenster: Live-Status, Verlauf und Einstellungen der Backup-Paare.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use crate::backup::{self, DriveInfo, HistoryEntry, Live, RunInfo};
use crate::config::{BackupPair, Config};
use crate::drive_link::Link;
use crate::style::{self, ACCENT, ERR, MUTED, OK, WARN};
use crate::system::format_bytes;
use fotocore::{tk, tr, trn};

/// Unterreiter des Reiters „Backup“ (der Backup-Verlauf steht unter „Verlauf“).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Status,
    Settings,
}


pub struct BackupPanel {
    pub tab: Tab,
    /// Bearbeitete Paare (Einstellungen).
    pairs: Vec<BackupPair>,
    /// Gespeicherter Stand (für Status/Verlauf und „ungespeichert“).
    saved: Vec<BackupPair>,
    removed_pairs: Vec<String>,
    drives: Vec<DriveInfo>,
    /// Anbindung je Laufwerkswurzel (mit den Laufwerken aktualisiert).
    links: HashMap<String, Option<Link>>,
    chosen_drive: HashMap<String, String>,
    run_info: HashMap<String, RunInfo>,
    history: Vec<HistoryEntry>,
    history_filter: Option<String>,
    expanded: Option<usize>,
    live: Option<Live>,
    pub message: Option<(String, bool)>,
    last_refresh: Instant,
    drives_at: Instant,
    cancel_requested: bool,
    catalog: String,
}

fn new_pair_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    blake3::hash(format!("{t}-{}", std::process::id()).as_bytes()).to_hex()[..12].to_string()
}

fn norm(p: &str) -> String {
    let mut s = fotocore::os::native_seps(p.trim()).to_lowercase();
    while s.len() > 1 && s.ends_with(fotocore::os::SEP) {
        s.pop();
    }
    s
}

fn is_within(inner: &str, outer: &str) -> bool {
    let (i, o) = (norm(inner), norm(outer));
    i == o || i.starts_with(&format!("{o}{}", fotocore::os::SEP))
}

fn local(ts: i64, fmt: &str) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&chrono::Local).format(fmt).to_string()).unwrap_or_default()
}

/// Warnkasten „Backup nicht fertig“ (für Status und Übersicht).
pub fn incomplete_box(ui: &mut egui::Ui, info: &RunInfo, drive_connected: bool) {
    let Some(reason) = info.incomplete() else { return };
    egui::Frame::new()
        .fill(Color32::from_rgb(48, 38, 18))
        .stroke(egui::Stroke::new(1.0, WARN))
        .corner_radius(6)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                style::dot(ui, WARN);
                ui.label(RichText::new(tr!("Backup nicht fertig")).strong().color(WARN));
            });
            let when = if info.last_end > 0 && info.open_start <= info.last_start {
                format!(" – {}", local(info.last_end, tr!("%d.%m. um %H:%M")))
            } else {
                String::new()
            };
            // Gespeicherter Grund (feste Gründe sind Schlüssel, siehe backup_state)
            ui.label(format!("{}{when}", fotocore::i18n::t(&reason)));
            let p = info.pending_text();
            if !p.is_empty() {
                ui.label(RichText::new(p).strong());
            }
            ui.label(RichText::new(trn!(info.files, "Bisher gesichert: {n} Datei · {size}", "Bisher gesichert: {n} Dateien · {size}", size = format_bytes(info.bytes))).color(MUTED));
            let next = if info.interrupted == backup::REASON_CANCELLED {
                tr!("Mit „Backup jetzt starten“ geht es dort weiter, wo es aufgehört hat.")
            } else if info.interrupted == backup::REASON_ERROR {
                tr!("Details im Verlauf. Der nächste Lauf setzt fort.")
            } else if drive_connected {
                tr!("Platte ist wieder da – das Backup wird in Kürze automatisch fortgesetzt.")
            } else {
                tr!("Wird automatisch fortgesetzt, sobald die Platte wieder angeschlossen ist.")
            };
            ui.label(RichText::new(next).small().color(MUTED));
        });
}

/// Warnkasten „Platte langsam angeschlossen“.
pub fn speed_box(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(Color32::from_rgb(48, 38, 18))
        .stroke(egui::Stroke::new(1.0, WARN))
        .corner_radius(6)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                style::dot(ui, WARN);
                ui.label(RichText::new(tr!("Backup-Platte langsamer als möglich")).strong().color(WARN));
            });
            ui.label(text);
        });
}

fn dur(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{} h {:02} min", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Laufwerkswurzel zur Anzeige, wenn die Platte nicht angeschlossen ist.
fn pending_root(p: &BackupPair) -> String {
    let l = if p.bind_drive_letter.is_empty() { "?:" } else { p.bind_drive_letter.as_str() };
    format!("{l}\\")
}

fn drive_text(d: &DriveInfo) -> String {
    let label = if d.label.is_empty() { tr!("Laufwerk").to_string() } else { d.label.clone() };
    tr!(
        "{root} {label}  ({free} frei von {total})",
        root = d.root.trim_end_matches('\\'),
        label,
        free = format_bytes(d.free),
        total = format_bytes(d.total)
    )
}

impl BackupPanel {
    pub fn new(cfg: &Config, tab: Tab) -> BackupPanel {
        let mut w = BackupPanel {
            tab,
            pairs: cfg.backups.clone(),
            saved: cfg.backups.clone(),
            removed_pairs: Vec::new(),
            drives: Vec::new(),
            links: HashMap::new(),
            chosen_drive: HashMap::new(),
            run_info: HashMap::new(),
            history: Vec::new(),
            history_filter: None,
            expanded: None,
            live: None,
            message: None,
            last_refresh: Instant::now(),
            drives_at: Instant::now(),
            cancel_requested: false,
            catalog: crate::settings_ui::catalog_root(cfg),
        };
        w.refresh(true);
        if w.pairs.is_empty() && w.tab == Tab::Settings {
            w.add_pair();
        }
        w
    }

    pub fn dirty(&self) -> bool {
        !self.chosen_drive.is_empty() || !self.removed_pairs.is_empty() || format!("{:?}", self.pairs) != format!("{:?}", self.saved)
    }

    fn refresh(&mut self, full: bool) {
        self.last_refresh = Instant::now();
        self.live = backup::read_live();
        if let Some(l) = &self.live
            && !l.running
        {
            self.cancel_requested = false;
        }
        if full || self.drives_at.elapsed() > Duration::from_secs(4) {
            // Von außen geänderte Jobs (fotoLib, Platte verknüpft) übernehmen, solange hier
            // nichts ungespeichert ist
            if !self.dirty()
                && let Ok(c) = Config::load()
                && format!("{:?}", c.backups) != format!("{:?}", self.saved)
            {
                self.pairs = c.backups.clone();
                self.saved = c.backups;
            }
            self.drives_at = Instant::now();
            self.drives = backup::list_drives();
            // Nur Backup-Platten abfragen (je Platte ein paar IOCTLs)
            let roots: Vec<String> = self
                .drives
                .iter()
                .filter(|d| self.saved.iter().any(|p| d.id.as_deref() == Some(p.drive_id.as_str())))
                .map(|d| d.root.clone())
                .collect();
            self.links = roots.into_iter().map(|r| (r.clone(), crate::drive_link::query(&r))).collect();
        }
        if let Ok(idx) = backup::Index::open_default() {
            self.run_info = self.saved.iter().map(|p| (p.id.clone(), idx.run_info(&p.id))).collect();
            self.history = idx.history(self.history_filter.as_deref(), 300);
        }
    }

    fn drive_of(&self, pair: &BackupPair) -> Option<&DriveInfo> {
        if let Some(root) = self.chosen_drive.get(&pair.id) {
            return self.drives.iter().find(|d| &d.root == root);
        }
        if pair.drive_id.is_empty() {
            return None;
        }
        self.drives.iter().find(|d| d.id.as_deref() == Some(pair.drive_id.as_str()))
    }

    fn pair_name(&self, id: &str) -> String {
        self.saved.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| tr!("(entfernt)").into())
    }

    /// Wechselt in die Einstellungen und legt ein erstes Paar an, falls noch keins existiert.
    pub fn open_setup(&mut self) {
        self.tab = Tab::Settings;
        if self.pairs.is_empty() {
            self.add_pair();
        }
    }

    fn add_pair(&mut self) {
        let source = self.catalog.clone();
        let last = Path::new(&source).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let p = BackupPair {
            id: new_pair_id(),
            name: if last.is_empty() { "Backup".into() } else { last.clone() },
            target_folder: if last.is_empty() { "FotoBackup".into() } else { format!("FotoBackup\\{last}") },
            source,
            ..Default::default()
        };
        let external: Vec<&DriveInfo> = self.drives.iter().filter(|d| !d.root.to_ascii_uppercase().starts_with("C:")).collect();
        if external.len() == 1 {
            self.chosen_drive.insert(p.id.clone(), external[0].root.clone());
        }
        self.pairs.push(p);
    }

    fn validate(&self) -> Result<(), String> {
        let mut seen: Vec<(String, String)> = Vec::new();
        for p in &self.pairs {
            let n = &p.name;
            if n.trim().is_empty() {
                return Err(tr!("Jedes Backup braucht einen Namen.").into());
            }
            if p.source.trim().is_empty() || !Path::new(p.source.trim()).is_dir() {
                return Err(tr!("„{n}“: Quellordner „{source}“ existiert nicht.", n, source = &p.source));
            }
            if p.drive_id.is_empty() && p.bind_drive_letter.is_empty() && !self.chosen_drive.contains_key(&p.id) {
                return Err(tr!("„{n}“: bitte eine Backup-Platte wählen.", n));
            }
            let t = p.target_folder.trim().trim_matches('\\');
            if t.is_empty() || t.contains(':') || t.starts_with('\\') || t.split('\\').any(|s| s == ".." || s == ".") {
                return Err(tr!("„{n}“: Zielordner muss ein Ordner auf der Platte sein, z. B. „FotoBackup\\Catalog“.", n));
            }
            if t.eq_ignore_ascii_case(backup::REMOVED_DIR) {
                return Err(tr!("„{n}“: „{dir}“ ist reserviert.", n, dir = backup::REMOVED_DIR));
            }
            if let Some(d) = self.drive_of(p) {
                let target = format!("{}{}", d.root, t);
                if is_within(&target, &p.source) || is_within(&p.source, &target) {
                    return Err(tr!("„{n}“: Quelle und Ziel dürfen nicht ineinander liegen.", n));
                }
                if let Some(f) = p.folders.iter().find(|f| is_within(&target, f) || is_within(f, &target)) {
                    return Err(tr!("„{n}“: Ordner „{f}“ und das Ziel dürfen nicht ineinander liegen.", n, f));
                }
            }
            let drive_key = self.chosen_drive.get(&p.id).cloned().unwrap_or_else(|| p.drive_id.clone());
            let key = (drive_key, norm(t));
            if seen.contains(&key) {
                return Err(tr!("„{n}“: dieses Ziel nutzt bereits ein anderes Backup.", n));
            }
            seen.push(key);
        }
        Ok(())
    }

    pub fn save(&mut self) -> bool {
        if let Err(e) = self.validate() {
            self.message = Some((e, false));
            self.tab = Tab::Settings;
            return false;
        }
        if !self.dirty() {
            return true;
        }
        let chosen: Vec<(String, String)> = self.chosen_drive.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (pair_id, root) in chosen {
            match backup::ensure_drive_marker(&root) {
                Ok(id) => {
                    let label = self.drives.iter().find(|d| d.root == root).map(|d| d.label.clone()).unwrap_or_default();
                    if let Some(p) = self.pairs.iter_mut().find(|p| p.id == pair_id) {
                        p.drive_id = id;
                        p.bind_drive_letter.clear();
                        p.drive_label = if label.is_empty() { root.trim_end_matches('\\').to_string() } else { label };
                    }
                }
                Err(e) => {
                    self.message = Some((tr!("Platte {root} konnte nicht vorbereitet werden: {e}", root, e = format!("{e:#}")), false));
                    return false;
                }
            }
        }
        self.chosen_drive.clear();
        for p in &mut self.pairs {
            p.name = p.name.trim().to_string();
            p.target_folder = p.target_folder.trim().trim_matches('\\').to_string();
            p.source = p.source.trim().trim_end_matches('\\').to_string();
        }
        let pairs = self.pairs.clone();
        match Config::update(|c| {
            c.backups = pairs.clone();
            c.backup_setup_offered = true;
        }) {
            Ok(c) => {
                if let Ok(idx) = backup::Index::open_default() {
                    for id in self.removed_pairs.drain(..) {
                        let _ = idx.forget_pair(&id);
                    }
                }
                self.pairs = c.backups.clone();
                self.saved = c.backups;
                self.message = Some((tr!("Gespeichert. Neue Backups starten automatisch, sobald die Platte erkannt wird.").into(), true));
                self.refresh(true);
                true
            }
            Err(e) => {
                self.message = Some((tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), false));
                false
            }
        }
    }

    fn request_now(&mut self) {
        if self.dirty() && !self.save() {
            return;
        }
        match std::fs::write(backup::now_request_path(), b"now") {
            Ok(()) => self.message = Some((tr!("Backup angefordert – startet in wenigen Sekunden.").into(), true)),
            Err(e) => self.message = Some((tr!("Backup konnte nicht angefordert werden: {e}", e), false)),
        }
        self.tab = Tab::Status;
    }

    fn request_cancel(&mut self) {
        if std::fs::write(backup::cancel_request_path(), b"cancel").is_ok() {
            self.cancel_requested = true;
            self.message = Some((tr!("Abbruch angefordert – der Lauf endet nach der aktuellen Datei.").into(), true));
        }
    }

    // -- Status ------------------------------------------------------------

    fn tab_status(&mut self, ui: &mut egui::Ui) {
        let live = self.live.clone();
        let running = live.as_ref().is_some_and(|l| l.running);
        style::section(ui, "", |ui| {
            match &live {
                Some(l) if l.running => {
                    let stale = now() - l.updated.max(l.started) > 600;
                    ui.horizontal(|ui| {
                        if l.paused {
                            style::dot(ui, WARN);
                        } else {
                            ui.add(egui::Spinner::new().size(22.0).color(ACCENT));
                        }
                        ui.vertical(|ui| {
                            ui.label(RichText::new(tr!("Backup „{name}“ läuft", name = &l.name)).size(17.0).strong().color(Color32::WHITE));
                            ui.label(
                                RichText::new(tr!(
                                    "auf {drive} · seit {time} ({dur})",
                                    drive = l.drive.trim_end_matches('\\'),
                                    time = local(l.started, "%H:%M"),
                                    dur = dur(now() - l.started)
                                ))
                                .color(MUTED),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    if l.paused {
                        ui.label(RichText::new(tr!("Pausiert, solange eine SD-Karte synchronisiert wird.")).color(WARN));
                    }
                    if stale {
                        ui.label(RichText::new(tr!("Seit über 10 Minuten keine Rückmeldung – läuft fotoSync noch?")).color(WARN));
                    }
                    egui::Frame::new()
                        .fill(Color32::from_rgb(22, 24, 28))
                        .corner_radius(6)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(&l.text).monospace());
                            let rate = backup::throughput_text(l.write_mb_s, l.verify_mb_s);
                            let line = [l.link.clone(), rate].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                            if !line.is_empty() {
                                ui.label(RichText::new(line).color(MUTED));
                            }
                        });
                    if !l.speed_warning.is_empty() {
                        ui.add_space(4.0);
                        speed_box(ui, &l.speed_warning);
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let txt = if self.cancel_requested { tr!("Abbruch angefordert …") } else { tr!("Backup abbrechen") };
                        if ui.add_enabled(!self.cancel_requested, egui::Button::new(txt)).clicked() {
                            self.request_cancel();
                        }
                        style::hint(ui, tr!("Ein abgebrochener Lauf hinterlässt keine halben Dateien und wird beim nächsten Mal fortgesetzt."));
                    });
                }
                _ => {
                    let unfinished = self.run_info.values().any(|i| i.incomplete().is_some());
                    ui.horizontal(|ui| {
                        if unfinished {
                            style::dot(ui, WARN);
                            ui.label(RichText::new(tr!("Backup nicht fertig")).size(17.0).strong().color(WARN));
                        } else {
                            style::dot(ui, MUTED);
                            ui.label(RichText::new(tr!("Kein Backup aktiv")).size(17.0).strong().color(Color32::WHITE));
                        }
                    });
                    if let Some(l) = &live
                        && l.updated > 0
                    {
                        ui.label(
                            RichText::new(tr!("Letzter Lauf „{name}“ endete {time}:", name = &l.name, time = local(l.updated, tr!("%d.%m.%Y um %H:%M"))))
                                .color(MUTED),
                        );
                        ui.label(RichText::new(&l.text).color(if l.ok { OK } else { WARN }));
                    }
                    ui.add_space(4.0);
                    if !self.saved.is_empty() && ui.add(style::primary(tr!("Backup jetzt starten"))).clicked() {
                        self.request_now();
                    }
                }
            }
        });

        if self.saved.is_empty() {
            style::section(ui, tr!("Noch kein Backup eingerichtet"), |ui| {
                ui.label(tr!("Lege fest, welcher Ordner auf welche Platte gesichert wird."));
                if ui.add(style::primary(tr!("Backup einrichten …"))).clicked() {
                    if self.pairs.is_empty() {
                        self.add_pair();
                    }
                    self.tab = Tab::Settings;
                }
            });
            return;
        }

        for p in self.saved.clone() {
            let info = self.run_info.get(&p.id).cloned().unwrap_or_default();
            let drive = self.drive_of(&p).cloned();
            let link = drive.as_ref().and_then(|d| self.links.get(&d.root).cloned().flatten());
            let is_running = running && live.as_ref().is_some_and(|l| l.pair == p.id);
            style::section(ui, &p.name, |ui| {
                ui.horizontal(|ui| {
                    let (c, t) = match (&drive, p.enabled) {
                        (_, false) => (MUTED, tr!("deaktiviert").to_string()),
                        (Some(d), _) => (OK, tr!("{drive} angeschlossen", drive = drive_text(d))),
                        (None, _) => (WARN, tr!("Platte „{name}“ nicht angeschlossen", name = &p.drive_label)),
                    };
                    style::dot(ui, c);
                    ui.label(RichText::new(t).color(MUTED));
                });
                egui::Grid::new(format!("st-{}", p.id)).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                    ui.label(RichText::new(tr!("Quelle")).color(MUTED));
                    ui.label(&p.source);
                    ui.end_row();
                    if !p.folders.is_empty() {
                        ui.label(RichText::new(tr!("Weitere Ordner")).color(MUTED));
                        ui.label(p.folders.join("\n"));
                        ui.end_row();
                    }
                    ui.label(RichText::new(tr!("Ziel")).color(MUTED));
                    ui.label(format!("{}{}", drive.as_ref().map(|d| d.root.clone()).unwrap_or_else(|| pending_root(&p)), p.target_folder));
                    ui.end_row();
                    ui.label(RichText::new(tr!("Gesichert")).color(MUTED));
                    ui.label(trn!(info.files, "{n} Datei · {size}", "{n} Dateien · {size}", size = format_bytes(info.bytes)));
                    ui.end_row();
                    if let Some(l) = &link {
                        ui.label(RichText::new(tr!("Verbindung")).color(MUTED));
                        let c = if l.problem().is_some() { WARN } else { OK };
                        let cap = match l.usb {
                            Some(u) if u.capable > u.speed => tr!(" (kann {speed})", speed = u.capable.name()),
                            _ => String::new(),
                        };
                        ui.label(RichText::new(format!("{}{cap} · {}", l.text(), l.product)).color(c));
                        ui.end_row();
                    }
                    let rate = backup::throughput_text(info.write_mb_s, info.verify_mb_s);
                    if !rate.is_empty() {
                        ui.label(RichText::new(tr!("Tempo")).color(MUTED));
                        let via = if info.link.is_empty() { String::new() } else { tr!(" (über {link})", link = fotocore::i18n::t(&info.link)) };
                        ui.label(tr!("{rate}{via} – letzter Lauf", rate, via));
                        ui.end_row();
                    }
                    if info.removed_pending > 0 {
                        ui.label(RichText::new(tr!("Wartend")).color(MUTED));
                        ui.label(tr!(
                            "{n} Dateien in „{dir}“ (endgültig nach {days} Tagen)",
                            n = info.removed_pending,
                            dir = backup::REMOVED_DIR,
                            days = p.grace_days
                        ));
                        ui.end_row();
                    }
                    ui.label(RichText::new(tr!("Letzter Lauf")).color(MUTED));
                    if info.last_end > 0 {
                        let unfinished = !is_running && info.incomplete().is_some();
                        ui.label(
                            RichText::new(format!(
                                "{} ({}){}",
                                local(info.last_end, tr!("%d.%m.%Y %H:%M")),
                                dur(info.last_end - info.last_start),
                                if unfinished { tr!(" · nicht fertig") } else { "" }
                            ))
                            .color(if info.ok { OK } else { WARN }),
                        );
                    } else {
                        ui.label(tr!("noch nie"));
                    }
                    ui.end_row();
                    ui.label(RichText::new(tr!("Nächster Lauf")).color(MUTED));
                    ui.label(if is_running {
                        tr!("läuft gerade").to_string()
                    } else if !p.enabled {
                        "–".into()
                    } else if drive.is_none() {
                        tr!("sobald die Platte angesteckt wird").into()
                    } else if info.last_end == 0 {
                        tr!("in Kürze").into()
                    } else if info.should_resume() {
                        tr!("in Kürze – setzt den unterbrochenen Lauf fort").into()
                    } else {
                        let next = info.last_end + p.interval_hours.max(1) as i64 * 3600;
                        if next <= now() {
                            tr!("in Kürze").into()
                        } else {
                            tr!("{time} (alle {h} h)", time = local(next, tr!("%d.%m. %H:%M")), h = p.interval_hours)
                        }
                    });
                    ui.end_row();
                    ui.label(RichText::new("Library-DB").color(MUTED));
                    if !p.library_db {
                        ui.label(RichText::new(tr!("wird nicht mitgesichert")).color(MUTED));
                    } else if !info.db_backup_error.is_empty() {
                        ui.label(RichText::new(&info.db_backup_error).color(WARN));
                    } else if info.db_backup_at > 0 {
                        ui.label(format!("{} · {}", local(info.db_backup_at, tr!("%d.%m.%Y %H:%M")), info.db_backup));
                    } else {
                        ui.label(tr!("noch nie"));
                    }
                    ui.end_row();
                });
                if !is_running {
                    incomplete_box(ui, &info, drive.is_some());
                    // Aktuelle Verbindung zählt; ohne Platte die Meldung des letzten Laufs
                    // (eine Meldung des letzten Laufs nur, solange die Verbindung noch dieselbe ist)
                    let warn = link.as_ref().and_then(|l| l.problem()).or_else(|| {
                        let same_link = link.as_ref().is_none_or(|l| l.text() == info.link);
                        (!info.speed_warning.is_empty() && same_link).then(|| info.speed_warning.clone())
                    });
                    if let Some(w) = warn {
                        speed_box(ui, &w);
                    }
                }
                if !info.summary.is_empty() {
                    ui.label(RichText::new(&info.summary).small().color(MUTED));
                }
            });
        }
    }

    // -- Verlauf -----------------------------------------------------------

    fn tab_history(&mut self, ui: &mut egui::Ui) {
        let mut refilter = false;
        ui.horizontal(|ui| {
            ui.label("Backup:");
            let sel = self.history_filter.as_ref().map(|id| self.pair_name(id)).unwrap_or_else(|| tr!("Alle").into());
            egui::ComboBox::from_id_salt("hist-filter").selected_text(sel).show_ui(ui, |ui| {
                refilter |= ui.selectable_value(&mut self.history_filter, None, tr!("Alle")).changed();
                for p in self.saved.clone() {
                    refilter |= ui.selectable_value(&mut self.history_filter, Some(p.id.clone()), p.name.clone()).changed();
                }
            });
            ui.label(RichText::new(trn!(self.history.len(), "{n} Lauf", "{n} Läufe")).color(MUTED));
        });
        if refilter {
            self.expanded = None;
            self.refresh(false);
        }
        ui.add_space(6.0);
        if self.history.is_empty() {
            style::section(ui, "", |ui| {
                ui.label(tr!("Noch keine Backup-Läufe aufgezeichnet."));
            });
            return;
        }
        use fotocore::ui_kit::{self, Cell, Row, Status};
        let multi = self.history_filter.is_none() && self.saved.len() > 1;
        let names: HashMap<String, String> = self.saved.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
        let mut headers = vec![tr!("Beginn"), tr!("Dauer")];
        if multi {
            headers.push("Backup");
        }
        headers.extend([tr!("Kopiert"), tr!("Tempo"), tr!("Entfernt"), tr!("Geprüft")]);
        let rows: Vec<Row> = self
            .history
            .iter()
            .map(|h| {
                let status = if h.cancelled || !h.interrupted.is_empty() && h.errors.is_empty() {
                    Status::Warn
                } else if h.ok {
                    Status::Ok
                } else {
                    Status::Error
                };
                let mut cells = vec![
                    if h.interrupted.is_empty() {
                        Cell::new(local(h.started, tr!("%d.%m.%Y %H:%M")))
                    } else {
                        Cell::new(tr!("{time} · nicht fertig", time = local(h.started, tr!("%d.%m.%Y %H:%M"))))
                            .color(WARN)
                            .tip(fotocore::i18n::t(&h.interrupted))
                    },
                    Cell::new(dur(h.ended - h.started)),
                ];
                if multi {
                    cells.push(Cell::new(names.get(&h.pair).cloned().unwrap_or_else(|| tr!("(entfernt)").into())));
                }
                cells.push(Cell::new(if h.copied > 0 { format!("{} ({})", h.copied, format_bytes(h.copied_bytes)) } else { "–".into() }));
                let tip = [backup::throughput_text(h.write_mb_s, h.verify_mb_s), h.link.clone(), h.speed_warning.clone()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("
");
                let mut rate = Cell::new(if h.write_mb_s > 0.0 { format!("{:.0} MB/s", h.write_mb_s) } else { "–".into() }).tip(tip);
                if !h.speed_warning.is_empty() {
                    rate = rate.color(WARN);
                }
                cells.push(rate);
                cells.push(
                    Cell::new(if h.removed + h.purged > 0 { format!("{} / {}", h.removed, h.purged) } else { "–".into() })
                        .tip(tr!("nach „_entfernt“ verschoben / endgültig gelöscht")),
                );
                cells.push(Cell::new(if h.repaired > 0 { tr!("{n} ({m} repariert)", n = h.verified, m = h.repaired) } else { h.verified.to_string() }));
                Row { status, cells }
            })
            .collect();
        let history = &self.history;
        let expanded = &mut self.expanded;
        style::section(ui, "", |ui| {
            ui_kit::history_table(ui, "backup-history", &headers, &rows, expanded, |ui, i| {
                let h = &history[i];
                ui.label(RichText::new(tr!("Lauf vom {time}", time = local(h.started, tr!("%d.%m.%Y %H:%M:%S")))).strong());
                ui.label(&h.summary);
                let rate = backup::throughput_text(h.write_mb_s, h.verify_mb_s);
                let line = [rate, h.link.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                if !line.is_empty() {
                    ui.label(RichText::new(line).color(MUTED));
                }
                if !h.speed_warning.is_empty() {
                    ui.label(RichText::new(&h.speed_warning).color(WARN));
                }
                if !h.interrupted.is_empty() {
                    ui.label(RichText::new(tr!("Nicht fertig: {why}.", why = fotocore::i18n::t(&h.interrupted))).strong().color(WARN));
                    let p = backup::pending_text(h.pending_files, h.pending_bytes);
                    if !p.is_empty() {
                        ui.label(RichText::new(p).color(WARN));
                    }
                } else if h.cancelled {
                    ui.label(RichText::new(tr!("Abgebrochen.")).color(WARN));
                }
                if !h.errors.is_empty() {
                    ui.add_space(4.0);
                    let lines: Vec<(Status, String)> = h.errors.lines().map(|e| (Status::Error, e.to_string())).collect();
                    ui_kit::log_lines(ui, "backup-errors", &lines, 260.0);
                }
            });
        });
    }

    // -- Einstellungen -----------------------------------------------------

    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        style::section(ui, "", |ui| {
            ui.label(RichText::new(tr!("So funktioniert das Backup")).strong());
            style::hint(
                ui,
                tr!("Die Ordnerstruktur der Quelle wird auf die Platte gespiegelt. Neue und geänderte Dateien werden kopiert und geprüft, \
                 umbenannte erkannt. Im Katalog gelöschte Dateien wandern auf der Platte zuerst nach „_entfernt\\<Datum>“ und werden erst \
                 nach der Wartefrist endgültig gelöscht. Andere Daten auf der Platte bleiben unberührt. Jede Datei wird regelmäßig \
                 erneut gelesen und mit ihrer Prüfsumme verglichen."),
            );
        });
        let drives = self.drives.clone();
        let mut remove = None;
        for i in 0..self.pairs.len() {
            let pid = self.pairs[i].id.clone();
            let current = self.drive_of(&self.pairs[i]).cloned();
            let mut chosen: Option<String> = None;
            let mut msg: Option<String> = None;
            let title = if self.pairs[i].name.trim().is_empty() { "Backup".to_string() } else { self.pairs[i].name.clone() };
            style::section(ui, &title, |ui| {
                let p = &mut self.pairs[i];
                let w = (ui.available_width() - 190.0).max(240.0);
                egui::Grid::new(format!("bk-{pid}")).num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                    ui.label(tr!("Name:"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(220.0));
                        ui.checkbox(&mut p.enabled, tr!("aktiv"));
                    });
                    ui.end_row();

                    ui.label(tr!("Quelle:"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut p.source).desired_width(w - 115.0));
                        if ui.button(tr!("Durchsuchen …")).clicked() {
                            let mut dlg = rfd::FileDialog::new().set_title(tr!("Zu sichernden Ordner wählen"));
                            if Path::new(p.source.trim()).is_dir() {
                                dlg = dlg.set_directory(p.source.trim());
                            }
                            if let Some(f) = dlg.pick_folder() {
                                p.source = f.display().to_string();
                            }
                        }
                    });
                    ui.end_row();

                    // Weitere Ordner (z. B. in fotoLib per Rechtsklick „Zu Backup hinzufügen“)
                    ui.label(tr!("Weitere Ordner:"));
                    ui.vertical(|ui| {
                        let mut drop = None;
                        for (i, f) in p.folders.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(f);
                                if ui.small_button("✕").on_hover_text(tr!("Nicht mehr sichern – die Kopien wandern nach „_entfernt“")).clicked() {
                                    drop = Some(i);
                                }
                            });
                        }
                        if let Some(i) = drop {
                            p.folders.remove(i);
                        }
                        if ui.button(tr!("Ordner hinzufügen …")).on_hover_text(tr!("Ordner außerhalb der Quelle zusätzlich sichern")).clicked()
                            && let Some(f) = rfd::FileDialog::new().set_title(tr!("Ordner zum Backup hinzufügen")).pick_folder()
                            && let Err(e) = p.add_folder(&f)
                        {
                            msg = Some(e);
                        }
                    });
                    ui.end_row();

                    ui.label(tr!("Backup-Platte:"));
                    let sel = match &current {
                        Some(d) => drive_text(d),
                        None if !p.bind_drive_letter.is_empty() => {
                            tr!("{drive} – wird beim Anstecken eingerichtet", drive = &p.bind_drive_letter)
                        }
                        None if !p.drive_id.is_empty() => {
                            tr!("{drive} – nicht angeschlossen", drive = if p.drive_label.is_empty() { tr!("Platte") } else { p.drive_label.as_str() })
                        }
                        None => tr!("Platte wählen …").into(),
                    };
                    egui::ComboBox::from_id_salt(format!("drv-{pid}")).width(w).selected_text(sel).show_ui(ui, |ui| {
                        if drives.is_empty() {
                            ui.label(tr!("Keine geeignete Platte gefunden."));
                        }
                        for d in &drives {
                            let is_sel = current.as_ref().is_some_and(|c| c.root == d.root);
                            let mut text = drive_text(d);
                            if d.id.is_some() {
                                text.push_str(tr!("  · bereits Backup-Platte"));
                            }
                            if ui.selectable_label(is_sel, text).clicked() {
                                chosen = Some(d.root.clone());
                            }
                        }
                    });
                    ui.end_row();

                    ui.label(tr!("Zielordner:"));
                    ui.horizontal(|ui| {
                        let root = current.as_ref().map(|d| d.root.clone()).unwrap_or_else(|| pending_root(p));
                        ui.label(RichText::new(root).monospace().color(MUTED));
                        ui.add(egui::TextEdit::singleline(&mut p.target_folder).desired_width(w - 40.0));
                    });
                    ui.end_row();

                    ui.label(tr!("Gelöschte behalten:"));
                    ui.add(egui::DragValue::new(&mut p.grace_days).range(0..=3650).suffix(tr!(" Tage in „_entfernt“")));
                    ui.end_row();
                    ui.label(tr!("Prüflauf:"));
                    ui.add(egui::DragValue::new(&mut p.scrub_days).range(7..=3650).prefix(tr!("jede Datei alle ")).suffix(tr!(" Tage")));
                    ui.end_row();
                    ui.label(tr!("Intervall:"));
                    ui.add(egui::DragValue::new(&mut p.interval_hours).range(1..=720).prefix(tr!("alle ")).suffix(tr!(" h, und beim Anstecken")));
                    ui.end_row();
                    ui.label(tr!("Schutzgrenze:"));
                    ui.add(egui::DragValue::new(&mut p.max_removal_percent).range(1..=100).suffix(" %")).on_hover_text(tr!(
                        "Fehlen im Katalog auf einmal mehr Dateien als dieser Anteil (z. B. Platte nicht erreichbar), \
                         wird auf dem Backup nichts entfernt."
                    ));
                    ui.end_row();
                    ui.label("Library-DB:");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut p.library_db, tr!("mitsichern")).on_hover_text(tr!(
                            "Bei jedem Lauf eine geprüfte Kopie der Library-Datenbank in „_fotoSync“ im Zielordner ablegen \
                             (nur wenn sie sich geändert hat). Ausgeblendete Ordner, Alben und Personen werden daraus entfernt."
                        ));
                        ui.add_enabled(
                            p.library_db,
                            egui::DragValue::new(&mut p.library_db_keep).range(1..=100).prefix(tr!("die letzten ")).suffix(tr!(" Stände behalten")),
                        );
                    });
                    ui.end_row();
                });
                ui.add_space(2.0);
                // Nur eine Zeile hoch: `with_layout` nähme die ganze restliche Höhe und
                // zentrierte den Knopf darin (Panel wurde dadurch viel zu hoch)
                let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(RichText::new(tr!("Backup entfernen")).color(ERR))
                        .on_hover_text(tr!("Entfernt nur die Einrichtung und den Verlauf – die Dateien auf der Platte bleiben."))
                        .clicked()
                    {
                        remove = Some(i);
                    }
                });
            });
            if let Some(root) = chosen {
                self.chosen_drive.insert(pid, root);
            }
            if let Some(m) = msg {
                self.message = Some((m, false));
            }
        }
        if let Some(i) = remove {
            let p = self.pairs.remove(i);
            self.chosen_drive.remove(&p.id);
            if self.saved.iter().any(|s| s.id == p.id) {
                self.removed_pairs.push(p.id);
            }
        }
        if ui.button(tr!("+ Backup hinzufügen")).clicked() {
            self.add_pair();
        }
    }
}

/// „5,0 GB“ → Bytes (Gegenstück zu `format_bytes`, Zahlformat der aktuellen Sprache).
fn parse_bytes(s: &str) -> Option<f64> {
    use fotocore::i18n::{decimal_sep, lang, thousands_sep};
    let s = s.trim();
    let (num, unit) = s.rsplit_once(' ')?;
    let v: f64 = num.trim().replace(thousands_sep(lang()), "").replace(decimal_sep(lang()), ".").parse().ok()?;
    let f = match unit {
        "B" => 1.0,
        "KB" | "kB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some(v * f)
}

/// Fortschritt (0..1) aus „Sichere i / n · a / b“ (Text von `backup::run`, übersetzt: der
/// Anfang bis zum ersten Platzhalter kommt aus derselben Vorlage).
fn live_progress(text: &str) -> Option<f32> {
    let tpl = tr!("Sichere {i} / {n} · {done} / {total}");
    let prefix = &tpl[..tpl.find('{').unwrap_or(0)];
    let rest = text.strip_prefix(prefix).or_else(|| text.strip_prefix("Sichere "))?;
    let (files, bytes) = rest.split_once(" · ")?;
    if let Some((a, b)) = bytes.split_once(" / ")
        && let (Some(a), Some(b)) = (parse_bytes(a), parse_bytes(b))
        && b > 0.0
    {
        return Some((a / b).clamp(0.0, 1.0) as f32);
    }
    let (a, b) = files.split_once(" / ")?;
    let (a, b): (f64, f64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (b > 0.0).then(|| (a / b).clamp(0.0, 1.0) as f32)
}

#[cfg(test)]
#[test]
fn progress_from_text() {
    assert_eq!(parse_bytes("5,0 GB"), Some(5e9));
    let p = live_progress("Sichere 540 / 50527 · 5,0 GB / 1078,9 GB").unwrap();
    assert!((p - 0.004634).abs() < 0.0001);
    assert_eq!(live_progress("Lese Index …"), None);
}

impl BackupPanel {
    /// Kompakte Live-Anzeige für die Übersicht. Gibt `true` zurück, wenn ein Backup läuft.
    pub fn overview_live(&mut self, ui: &mut egui::Ui) -> bool {
        if self.last_refresh.elapsed() > Duration::from_millis(1000) {
            self.refresh(false);
        }
        let Some(l) = self.live.clone().filter(|l| l.running) else { return false };
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
        egui::Frame::new()
            .fill(Color32::from_rgb(22, 24, 28))
            .stroke(egui::Stroke::new(1.0, ACCENT.linear_multiply(0.5)))
            .corner_radius(6)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if l.paused {
                        style::dot(ui, WARN);
                    } else {
                        ui.add(egui::Spinner::new().size(16.0).color(ACCENT));
                    }
                    ui.label(RichText::new(tr!("Backup „{name}“ läuft", name = &l.name)).strong().color(Color32::WHITE));
                    ui.label(
                        RichText::new(tr!(
                            "auf {drive} · seit {time} ({dur})",
                            drive = l.drive.trim_end_matches('\\'),
                            time = local(l.started, "%H:%M"),
                            dur = dur(now() - l.started)
                        ))
                            .color(MUTED),
                    );
                });
                let elapsed = (now() - l.started).max(1) as f32;
                match live_progress(&l.text) {
                    Some(p) => {
                        let eta = if p > 0.002 { tr!(" · noch ca. {dur}", dur = dur((elapsed / p * (1.0 - p)) as i64)) } else { String::new() };
                        ui.add(egui::ProgressBar::new(p).fill(ACCENT).text(format!("{} %{eta}", fotocore::i18n::decimal(p as f64 * 100.0, 1))));
                    }
                    None => {
                        ui.add(egui::ProgressBar::new(0.0).animate(true).fill(ACCENT));
                    }
                }
                ui.label(RichText::new(&l.text).small().color(MUTED));
                let rate = backup::throughput_text(l.write_mb_s, l.verify_mb_s);
                if !rate.is_empty() {
                    ui.label(RichText::new(rate).small().color(MUTED));
                }
                if !l.speed_warning.is_empty() {
                    ui.label(RichText::new(&l.speed_warning).small().color(WARN));
                }
                if l.paused {
                    ui.label(RichText::new(tr!("Pausiert, solange eine SD-Karte synchronisiert wird.")).small().color(WARN));
                }
            });
        ui.add_space(6.0);
        true
    }

    /// Zeichnet den Reiter (Unterreiter + Inhalt). Aufruf innerhalb des Bildlaufbereichs.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        if self.last_refresh.elapsed() > Duration::from_millis(1000) {
            self.refresh(false);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
        ui.horizontal(|ui| {
            if style::subtabs(ui, &mut self.tab, &[(Tab::Status, tk!("Status")), (Tab::Settings, tk!("Einstellungen"))]) {
                self.message = None;
            }
            if self.tab == Tab::Settings && !self.pairs.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Speichern und jetzt sichern")).clicked() {
                        self.request_now();
                    }
                });
            }
        });
        ui.add_space(10.0);
        match self.tab {
            Tab::Status => self.tab_status(ui),
            Tab::Settings => self.tab_settings(ui),
        }
    }

    /// Backup-Verlauf (Reiter „Verlauf“ → „Backups“).
    pub fn show_history(&mut self, ui: &mut egui::Ui) {
        if self.last_refresh.elapsed() > Duration::from_millis(1000) {
            self.refresh(false);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
        self.tab_history(ui);
    }
}
