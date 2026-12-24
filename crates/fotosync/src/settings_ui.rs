//! Einstellungsfenster mit Reitern: Übersicht, Verlauf (SD-Karten-Sync | Backups),
//! Backup (Status | Einstellungen), SD-Karten (Karten | Ziel & Benennung), Allgemein.
//! Jeder Bereich hat dieselbe Tiefe: oben das Thema, darunter Unterreiter.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, ViewportCommand};

use crate::backup::{self, DriveInfo};
use crate::config::{BackupPair, CardMode, Config, DeletePolicy};
use crate::style::{self, ERR, MUTED, OK, WARN};
use crate::system::{self, format_bytes};
use fotocore::meta::Meta;
use fotocore::naming::{self, Values};
use fotocore::{tk, tr, trn};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    History,
    Backup,
    Cards,
    General,
}

impl Tab {
    const ALL: [(Tab, &'static str); 5] = [
        (Tab::Overview, tk!("Übersicht")),
        (Tab::History, tk!("Verlauf")),
        (Tab::Backup, tk!("Backup")),
        (Tab::Cards, tk!("SD-Karten")),
        (Tab::General, tk!("Allgemein")),
    ];
}

/// Unterreiter von „Verlauf“
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryTab {
    Sync,
    Backup,
}

/// Unterreiter von „SD-Karten“
#[derive(Clone, Copy, PartialEq, Eq)]
enum CardsTab {
    Cards,
    Naming,
}

/// Ziel einer Reiter-Anfrage (Tray-Menü, `--tab`)
struct Target {
    tab: Tab,
    backup: Option<crate::backup_ui::Tab>,
    history: Option<HistoryTab>,
    cards: Option<CardsTab>,
}

/// Kennung des Vorlagenfelds „Fotos“ (Screenshot-Hook `FOTOSYNC_PLACEHOLDER_SHOT`).
const PHOTO_FIELD: &str = "sync-photo-folder";

/// Fenstertitel (Schlüssel; über ihn findet ein zweiter Aufruf das offene Fenster)
const TITLE: &str = tk!("fotoSync – Einstellungen");

fn tab_request_path() -> std::path::PathBuf {
    crate::config::app_dir().join("settings-tab.request")
}

/// `tab`: overview | history (= sync-history) | backup-history | backup (= backup-status) |
/// backup-settings | cards | naming | general
fn parse_tab(t: &str) -> Target {
    use crate::backup_ui::Tab as B;
    let (tab, backup, history, cards) = match t {
        "history" | "sync-history" => (Tab::History, None, Some(HistoryTab::Sync), None),
        "backup-history" => (Tab::History, None, Some(HistoryTab::Backup), None),
        "backup" | "backup-status" => (Tab::Backup, Some(B::Status), None, None),
        "backup-settings" => (Tab::Backup, Some(B::Settings), None, None),
        "cards" => (Tab::Cards, None, None, Some(CardsTab::Cards)),
        "naming" => (Tab::Cards, None, None, Some(CardsTab::Naming)),
        "general" => (Tab::General, None, None, None),
        _ => (Tab::Overview, None, None, None),
    };
    Target { tab, backup, history, cards }
}

struct Settings {
    cfg: Config,
    tab: Tab,
    history_tab: HistoryTab,
    cards_tab: CardsTab,
    patterns_text: String,
    photo_ext: String,
    video_ext: String,
    message: Option<(String, bool)>,
    last_refresh: Instant,
    removed_cards: Vec<String>,
    drives: Vec<DriveInfo>,
    run_info: HashMap<String, backup::RunInfo>,
    logo: Option<egui::TextureHandle>,
    dirty: bool,
    backup: crate::backup_ui::BackupPanel,
    sync_runs: Vec<crate::history::SyncRun>,
    sync_open: Option<(i64, Vec<crate::history::SyncFile>)>,
    backfilled: bool,
}

pub fn run_settings(tab: &str) -> eframe::Result {
    if crate::system::focus_existing(&fotocore::testmode::title(fotocore::i18n::t(TITLE))) || crate::system::focus_existing(&fotocore::testmode::title(TITLE)) {
        let _ = std::fs::write(tab_request_path(), tab);
        return Ok(());
    }
    let cfg = Config::load().unwrap_or_default();
    let target = parse_tab(tab);
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title(fotocore::i18n::t(TITLE)))
            .with_inner_size([crate::ui::fit_width(1120.0), crate::ui::fit_height(980.0)])
            .with_min_inner_size([620.0, 460.0])
            .with_icon(crate::ui::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "fotoSync-settings",
        options,
        Box::new(move |cc| {
            style::apply(&cc.egui_ctx);
            let backup = crate::backup_ui::BackupPanel::new(&cfg, target.backup.unwrap_or(crate::backup_ui::Tab::Status));
            let s = Settings {
                patterns_text: cfg.remove_patterns.join("\n"),
                photo_ext: cfg.photo_extensions.join(", "),
                video_ext: cfg.video_extensions.join(", "),
                cfg,
                tab: target.tab,
                history_tab: target.history.unwrap_or(HistoryTab::Sync),
                cards_tab: target.cards.unwrap_or(CardsTab::Cards),
                message: None,
                last_refresh: Instant::now() - Duration::from_secs(10),
                removed_cards: Vec::new(),
                drives: Vec::new(),
                run_info: HashMap::new(),
                logo: None,
                dirty: false,
                backup,
                sync_runs: Vec::new(),
                sync_open: None,
                backfilled: false,
            };
            Ok(Box::new(s))
        }),
    )
}

fn split_list(s: &str) -> Vec<String> {
    s.split([',', ' ', ';', '\n'])
        .map(|x| x.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|x| !x.is_empty())
        .collect()
}

/// Oberster fester Teil der Foto-Vorlage, z. B. `D:\Fotos\Fuji XT5\Catalog`.
pub fn catalog_root(cfg: &Config) -> String {
    cfg.photo_folder.split('\\').take_while(|p| !p.contains('{') && !p.contains('[')).collect::<Vec<_>>().join("\\")
}

fn fmt_time(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.with_timezone(&chrono::Local).format(tr!("%d.%m.%Y %H:%M")).to_string())
        .unwrap_or_default()
}

impl Settings {
    fn patterns(&self) -> Vec<String> {
        self.patterns_text.lines().map(|l| l.to_string()).filter(|l| !l.trim().is_empty()).collect()
    }

    fn preview(&self, orig: &str, ext: &str, video: bool, event: &str) -> Result<String, String> {
        let pats = naming::compile_patterns(&self.patterns())?;
        let name = naming::clean_name(orig, &pats);
        let meta = Meta { make: "FUJIFILM".into(), model: "X-T5".into(), lens: "XF16-55mmF2.8 R LM WR".into(), iso: "400".into(), ..Default::default() };
        let taken = chrono::NaiveDate::from_ymd_opt(2026, 12, 6).and_then(|d| d.and_hms_opt(21, 59, 34));
        let v = Values { taken, name: &name, orig, ext, meta: &meta, event, card: "X-T5" };
        let folder = naming::render(if video { &self.cfg.video_folder } else { &self.cfg.photo_folder }, &v)?;
        let file = naming::render(&self.cfg.file_name, &v)?;
        Ok(format!("{}\\{file}.{ext}", naming::tidy_path(&folder)))
    }

    fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        if let Ok(t) = std::fs::read_to_string(tab_request_path()) {
            let _ = std::fs::remove_file(tab_request_path());
            let target = parse_tab(t.trim());
            self.tab = target.tab;
            if let Some(sub) = target.backup {
                self.backup.tab = sub;
            }
            if let Some(sub) = target.history {
                self.history_tab = sub;
            }
            if let Some(sub) = target.cards {
                self.cards_tab = sub;
            }
        }
        if let Ok(h) = crate::history::History::open_default() {
            if !self.backfilled {
                self.backfilled = true;
                if let Ok(lib) = fotocore::library::Library::open_default() {
                    let _ = h.backfill_from_library(&lib.conn);
                }
            }
            self.sync_runs = h.runs(300);
        }
        if let Ok(c) = Config::load() {
            self.cfg.last_sync = c.last_sync;
            for card in c.cards {
                if self.cfg.card(&card.id).is_none() && !self.removed_cards.contains(&card.id) {
                    self.cfg.cards.push(card);
                }
            }
        }
        self.drives = backup::list_drives();
        if let Ok(idx) = backup::Index::open_default() {
            self.run_info = self.cfg.backups.iter().map(|p| (p.id.clone(), idx.run_info(&p.id))).collect();
        }
    }

    fn drive_for(&self, pair: &BackupPair) -> Option<&DriveInfo> {
        if pair.drive_id.is_empty() {
            return None;
        }
        self.drives.iter().find(|d| d.id.as_deref() == Some(pair.drive_id.as_str()))
    }

    fn save(&mut self) -> bool {
        if self.backup.dirty() && !self.backup.save() {
            self.message = self.backup.message.take();
            self.tab = Tab::Backup;
            return false;
        }
        let patterns = self.patterns();
        if let Err(e) = naming::compile_patterns(&patterns) {
            self.message = Some((e, false));
            return false;
        }
        if let Err(e) = self.preview("DSCF0001", "RAF", false, "Test").and_then(|_| self.preview("DSCF0001", "MOV", true, "")) {
            self.message = Some((tr!("Vorlage ungültig: {e}", e), false));
            return false;
        }
        let edited = self.cfg.clone();
        let photo_ext = split_list(&self.photo_ext);
        let video_ext = split_list(&self.video_ext);
        let removed_cards = self.removed_cards.clone();
        // Mit dem aktuellen Stand auf der Platte zusammenführen (der Dienst
        // schreibt z. B. neue Karten und Ereignisse)
        let res = Config::update(|c| {
            c.photo_folder = edited.photo_folder.clone();
            c.video_folder = edited.video_folder.clone();
            c.file_name = edited.file_name.clone();
            c.remove_patterns = patterns.clone();
            c.photo_extensions = photo_ext.clone();
            c.video_extensions = video_ext.clone();
            c.event_timeout_secs = edited.event_timeout_secs;
            c.autostart = edited.autostart;
            c.update_check = edited.update_check;
            c.update_auto = edited.update_auto;
            c.event_history = edited.event_history.clone();
            let mut cards = Vec::new();
            for card in &c.cards {
                if let Some(e) = edited.cards.iter().find(|x| x.id == card.id) {
                    let mut merged = card.clone();
                    merged.name = e.name.clone();
                    merged.mode = e.mode;
                    merged.delete_policy = e.delete_policy;
                    merged.auto_eject = e.auto_eject;
                    cards.push(merged);
                } else if !removed_cards.contains(&card.id) {
                    cards.push(card.clone()); // vom Dienst neu hinzugefügt
                }
            }
            c.cards = cards;
        });
        match res {
            Ok(c) => {
                let auto = system::set_autostart(c.autostart);
                self.cfg = c;
                self.photo_ext = self.cfg.photo_extensions.join(", ");
                self.video_ext = self.cfg.video_extensions.join(", ");
                self.dirty = false;
                self.message = Some(match auto {
                    Ok(()) => (tr!("Gespeichert.").into(), true),
                    Err(e) => (tr!("Gespeichert, aber Autostart fehlgeschlagen: {e}", e), false),
                });
                self.refresh();
                true
            }
            Err(e) => {
                self.message = Some((tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), false));
                false
            }
        }
    }

    // -- Reiter ----------------------------------------------------------

    fn tab_overview(&mut self, ui: &mut egui::Ui) {
        style::section(ui, tr!("SD-Karten"), |ui| {
            ui.label(if self.cfg.last_sync.is_empty() { tr!("Noch kein Sync durchgeführt.").to_string() } else { tr!("Letzter Sync: {last}", last = &self.cfg.last_sync) });
            let n = self.cfg.cards.iter().filter(|c| c.mode == CardMode::Sync).count();
            style::hint(
                ui,
                &trn!(n, "{n} Karte wird automatisch synchronisiert, sobald sie eingesteckt wird.", "{n} Karten werden automatisch synchronisiert, sobald sie eingesteckt werden."),
            );
        });
        style::section(ui, "Backup", |ui| {
            let running = self.backup.overview_live(ui);
            if self.cfg.backups.is_empty() {
                ui.label(tr!("Noch kein Backup eingerichtet."));
                if ui.add(style::primary(tr!("Backup einrichten"))).clicked() {
                    self.tab = Tab::Backup;
                    self.backup.open_setup();
                }
            }
            for p in &self.cfg.backups {
                let connected = self.drive_for(p).map(|d| d.root.clone());
                let info = self.run_info.get(&p.id);
                ui.horizontal(|ui| {
                    let (dot, txt) = match (&connected, p.enabled) {
                        (_, false) => (MUTED, tr!("deaktiviert").to_string()),
                        (Some(r), _) => (OK, tr!("Platte angeschlossen ({drive})", drive = r)),
                        (None, _) => (WARN, tr!("Platte „{name}“ nicht angeschlossen", name = &p.drive_label)),
                    };
                    style::dot(ui, dot);
                    ui.label(RichText::new(&p.name).strong());
                    ui.label(RichText::new(txt).color(MUTED));
                });
                if let Some(i) = info {
                    if i.last_end > 0 {
                        let removed = if i.removed_pending > 0 { tr!(", {n} in „_entfernt“", n = i.removed_pending) } else { String::new() };
                        ui.label(trn!(
                            i.files,
                            "Zuletzt {time}: {n} Datei, {size}{removed}",
                            "Zuletzt {time}: {n} Dateien, {size}{removed}",
                            time = fmt_time(i.last_end),
                            size = format_bytes(i.bytes),
                            removed
                        ));
                        if !running && i.incomplete().is_some() {
                            crate::backup_ui::incomplete_box(ui, i, connected.is_some());
                        } else if !i.summary.is_empty() {
                            ui.label(RichText::new(&i.summary).small().color(if i.ok { MUTED } else { WARN }));
                        }
                    } else if !running {
                        style::hint(ui, tr!("Noch nicht gelaufen."));
                    }
                }
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                if !self.cfg.backups.is_empty() {
                    if ui.add(style::primary(tr!("Backup-Status"))).clicked() {
                        self.tab = Tab::Backup;
                        self.backup.tab = crate::backup_ui::Tab::Status;
                    }
                    if ui.button(tr!("Backup-Verlauf")).clicked() {
                        self.tab = Tab::History;
                        self.history_tab = HistoryTab::Backup;
                    }
                    if ui.button(tr!("Backup-Einstellungen")).clicked() {
                        self.tab = Tab::Backup;
                        self.backup.tab = crate::backup_ui::Tab::Settings;
                    }
                }
            });
        });
        style::section(ui, tr!("Werkzeuge"), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(tr!("Fotos bewerten (fotoLib) …")).clicked() {
                    crate::daemon::open_rating();
                }
                if ui.button(tr!("Konfigurationsordner")).clicked() {
                    system::open_path(&crate::config::app_dir());
                }
                if ui.button(tr!("Log")).clicked() {
                    system::open_path(&crate::config::log_dir());
                }
                if ui.button(tr!("Hilfe")).on_hover_text(tr!("Handbuch zu fotoSync, fotoLib und fotoViewer")).clicked() {
                    crate::daemon::open_help("manual");
                }
                if ui.button(tr!("Versionen und Updates")).on_hover_text(tr!("Installierte Version, Versionshinweise und Updates")).clicked() {
                    crate::daemon::open_help("versions");
                }
            });
        });
    }

    fn tab_history(&mut self, ui: &mut egui::Ui) {
        use fotocore::ui_kit::{self, Cell, Row, Status};
        if self.sync_runs.is_empty() {
            style::section(ui, "", |ui| {
                ui.label(tr!("Noch keine SD-Karten synchronisiert."));
            });
            return;
        }
        let dash = |n: u64, s: String| if n > 0 { s } else { "–".to_string() };
        let rows: Vec<Row> = self
            .sync_runs
            .iter()
            .map(|r| Row {
                status: if r.cancelled {
                    Status::Warn
                } else if r.ok {
                    Status::Ok
                } else {
                    Status::Error
                },
                cells: vec![
                    Cell::new(fmt_time(r.started)),
                    Cell::new(&r.card_name),
                    Cell::new(if r.event.is_empty() { "–" } else { r.event.as_str() }),
                    Cell::new(dash(r.copied, format!("{} ({})", r.copied, format_bytes(r.copied_bytes)))),
                    Cell::new(dash(r.present, r.present.to_string())),
                    Cell::new(dash(r.deleted, r.deleted.to_string())),
                ],
            })
            .collect();
        let mut expanded = self.sync_open.as_ref().and_then(|(id, _)| self.sync_runs.iter().position(|r| r.id == *id));
        let before = expanded;
        let runs = &self.sync_runs;
        let open_files = self.sync_open.as_ref().map(|(_, f)| f.clone()).unwrap_or_default();
        style::section(ui, "", |ui| {
            ui_kit::history_table(ui, "sync-history", &[tr!("Zeitpunkt"), tr!("Karte"), tr!("Ereignis"), tr!("Kopiert"), tr!("Vorhanden"), tr!("Gelöscht")], &rows, &mut expanded, |ui, i| {
                let r = &runs[i];
                ui.label(trn!(
                    r.files,
                    "{n} Datei von {drive} · Dauer {secs} s{cancelled}",
                    "{n} Dateien von {drive} · Dauer {secs} s{cancelled}",
                    drive = fotocore::i18n::t(&r.drive),
                    secs = (r.ended - r.started).max(0),
                    cancelled = if r.cancelled { tr!(" · abgebrochen") } else { "" }
                ));
                for f in r.folders.lines() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(f).monospace());
                        if ui.small_button(tr!("Öffnen")).clicked() {
                            system::open_path(Path::new(f));
                        }
                    });
                }
                let errors: Vec<(Status, String)> = r.errors.lines().map(|e| (Status::Error, e.to_string())).collect();
                if !errors.is_empty() {
                    ui_kit::log_lines(ui, "sync-errors", &errors, 200.0);
                }
                ui.add_space(4.0);
                egui::CollapsingHeader::new(trn!(open_files.len(), "{n} Datei", "{n} Dateien")).id_salt(("files", r.id)).show(ui, |ui| {
                    let lines: Vec<(Status, String)> = open_files
                        .iter()
                        .map(|f| {
                            let (txt, st) = match f.outcome.as_str() {
                                "copied" => (tr!("kopiert"), Status::Ok),
                                "present" => (tr!("vorhanden"), Status::Info),
                                _ => (tr!("Fehler"), Status::Error),
                            };
                            let name = Path::new(&f.src).file_name().unwrap_or_default().to_string_lossy().to_string();
                            (st, format!("{txt}: {name} » {}{}", f.dest, if f.deleted { tr!(" (von Karte gelöscht)") } else { "" }))
                        })
                        .collect();
                    ui_kit::log_lines(ui, "sync-files", &lines, 360.0);
                });
            });
        });
        if expanded != before {
            self.sync_open = expanded.map(|i| {
                let id = self.sync_runs[i].id;
                (id, crate::history::History::open_default().map(|h| h.files(id)).unwrap_or_default())
            });
        }
    }

    fn tab_naming(&mut self, ui: &mut egui::Ui) {
        let w = (ui.available_width() - 170.0).max(250.0);
        let mut changed = false;
        style::section(ui, tr!("Zielordner und Dateiname"), |ui| {
            egui::Grid::new("paths").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label(tr!("Fotos:"));
                changed |= fotocore::ui_kit::placeholder_field(ui, PHOTO_FIELD, &mut self.cfg.photo_folder, w).changed();
                ui.end_row();
                ui.label(tr!("Videos:"));
                changed |= fotocore::ui_kit::placeholder_field(ui, "sync-video-folder", &mut self.cfg.video_folder, w).changed();
                ui.end_row();
                ui.label(tr!("Dateiname:"));
                ui.horizontal(|ui| {
                    changed |= fotocore::ui_kit::placeholder_field(ui, "sync-file-name", &mut self.cfg.file_name, w - 50.0).changed();
                    ui.label(RichText::new(".{ext}").color(MUTED));
                });
                ui.end_row();
                // oben ausrichten: das Feld darunter ist hoch
                ui.vertical(|ui| {
                    ui.add_space(fotocore::theme::space::XS);
                    ui.label(tr!("Aus Original-\nnamen entfernen:"));
                });
                ui.vertical(|ui| {
                    changed |= fotocore::ui_kit::remove_patterns_editor(ui, &mut self.patterns_text, w);
                });
                ui.end_row();
            });
        });
        self.dirty |= changed;
        style::section(ui, tr!("Vorschau"), |ui| {
            // Beispiel-Ereignis (nur für die Vorschau)
            let event = tr!("Weihnachtsmarkt");
            style::hint(ui, &tr!("Aufnahme am 06.12.2026 um 21:59:34, Ereignis „{event}“:", event));
            for (orig, ext, video, ev) in [
                ("DSCF0064", "RAF", false, event),
                ("DSCF0064", "JPG", false, event),
                ("DSCF0065", "HIF", false, ""),
                ("DSCF0066", "MOV", true, event),
                ("20261206_215934_DSCF0064 (1)", "JPG", false, ""),
            ] {
                match self.preview(orig, ext, video, ev) {
                    Ok(p) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("{orig}.{ext}")).monospace().color(MUTED));
                            ui.label("»");
                            ui.label(RichText::new(p).monospace());
                        });
                    }
                    Err(e) => {
                        ui.colored_label(ERR, e);
                    }
                }
            }
        });
        style::section(ui, tr!("Platzhalter"), |ui| {
            fotocore::ui_kit::placeholder_table(ui, "sync-placeholders");
        });
    }

    fn tab_cards(&mut self, ui: &mut egui::Ui) {
        style::section(ui, tr!("Bekannte SD-Karten"), |ui| {
            if self.cfg.cards.is_empty() {
                ui.label(tr!("Noch keine Karten gespeichert. Beim Einstecken einer neuen Karte wird nachgefragt."));
                return;
            }
            let mut remove = None;
            // Name bekommt den Platz, den Modus, Löschregel und „Entfernen“ übrig lassen. Feste
            // Größe: im Grid kappt ein Textfeld seine Wunschbreite sonst auf die (anfangs
            // schmale) Spaltenbreite des vorigen Frames und bleibt so dauerhaft klein.
            let name_w = (ui.available_width() - 720.0).clamp(220.0, 560.0);
            egui::Grid::new("cards").num_columns(5).striped(true).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.strong(tr!("Name"));
                ui.strong(tr!("Modus"));
                ui.strong(tr!("Nach dem Sync"));
                ui.strong(tr!("Auswerfen"));
                ui.strong("");
                ui.end_row();
                for card in &mut self.cfg.cards {
                    self.dirty |= ui.add_sized([name_w, ui.spacing().interact_size.y], fotocore::ui_kit::text_field(&mut card.name)).changed();
                    let before = (card.mode, card.delete_policy);
                    egui::ComboBox::from_id_salt(format!("mode-{}", card.id))
                        .selected_text(if card.mode == CardMode::Sync { tr!("Synchronisieren") } else { tr!("Ignorieren") })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut card.mode, CardMode::Sync, tr!("Synchronisieren"));
                            ui.selectable_value(&mut card.mode, CardMode::Ignore, tr!("Ignorieren"));
                        });
                    egui::ComboBox::from_id_salt(format!("del-{}", card.id)).selected_text(card.delete_policy.label()).show_ui(ui, |ui| {
                        for p in DeletePolicy::ALL {
                            ui.selectable_value(&mut card.delete_policy, p, p.label());
                        }
                    });
                    self.dirty |= before != (card.mode, card.delete_policy);
                    self.dirty |= ui
                        .checkbox(&mut card.auto_eject, tr!("automatisch"))
                        .on_hover_text(tr!("Karte nach einem Sync ohne Fehler auswerfen. Das Abschluss-Fenster kündigt es an und lässt es einmalig abwählen."))
                        .changed();
                    if ui.button(tr!("Entfernen")).on_hover_text(format!("ID {}", card.id)).clicked() {
                        remove = Some(card.id.clone());
                    }
                    ui.end_row();
                }
            });
            if let Some(id) = remove {
                self.cfg.cards.retain(|c| c.id != id);
                self.removed_cards.push(id);
                self.dirty = true;
            }
        });
        style::hint(ui, tr!("Gelöscht wird nur, wenn jede Datei auf dem Ziel Byte für Byte geprüft wurde. Im Zweifel bleibt die Datei auf der Karte."));
    }

    fn tab_general(&mut self, ui: &mut egui::Ui) {
        // Gilt sofort und für alle Programme (eigene Datei, nicht im Speichern-Knopf)
        style::section(ui, tr!("Sprache"), |ui| {
            fotocore::ui_kit::language_choice(ui);
        });
        style::section(ui, tr!("Allgemein"), |ui| {
            egui::Grid::new("general").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label(tr!("Foto-Endungen:"));
                self.dirty |= ui.add(egui::TextEdit::singleline(&mut self.photo_ext).desired_width(420.0)).changed();
                ui.end_row();
                ui.label(tr!("Video-Endungen:"));
                self.dirty |= ui.add(egui::TextEdit::singleline(&mut self.video_ext).desired_width(420.0)).changed();
                ui.end_row();
                ui.label(tr!("Ereignis-Abfrage:"));
                self.dirty |= ui.add(egui::Slider::new(&mut self.cfg.event_timeout_secs, 5..=300).suffix(tr!(" s bis Sync ohne Ereignis"))).changed();
                ui.end_row();
                ui.label(tr!("Autostart:"));
                self.dirty |= ui.checkbox(&mut self.cfg.autostart, tr!("Mit Windows starten")).changed();
                ui.end_row();
            });
        });
        self.section_testmode(ui);
        self.section_update(ui);
        style::section(ui, tr!("Verlauf und Protokoll"), |ui| {
            egui::Grid::new("retention").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label(tr!("Sync-Verlauf:"));
                ui.horizontal(|ui| {
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.cfg.history_keep_syncs).range(10..=100_000).speed(10))
                        .on_hover_text(tr!("Ältere SD-Karten-Syncs werden aus dem Verlauf gelöscht (die Fotos bleiben)."))
                        .changed();
                    ui.label(tr!("Syncs behalten"));
                });
                ui.end_row();
                ui.label(tr!("Backup-Verlauf:"));
                ui.horizontal(|ui| {
                    self.dirty |= ui
                        .add(egui::DragValue::new(&mut self.cfg.history_keep_backups).range(10..=100_000).speed(10))
                        .on_hover_text(tr!("Gilt je Backup. Ältere Läufe werden aus dem Verlauf gelöscht (die Sicherung bleibt)."))
                        .changed();
                    ui.label(tr!("Läufe je Backup behalten"));
                });
                ui.end_row();
                ui.label(tr!("Protokoll:"));
                ui.horizontal(|ui| {
                    let mut on = self.cfg.log_keep_days > 0;
                    if ui.checkbox(&mut on, tr!("kürzen nach")).changed() {
                        self.cfg.log_keep_days = if on { 30 } else { 0 };
                        self.dirty = true;
                    }
                    ui.add_enabled_ui(on, |ui| {
                        let mut days = self.cfg.log_keep_days.max(1);
                        if ui.add(egui::DragValue::new(&mut days).range(1..=3650)).changed() {
                            self.cfg.log_keep_days = days;
                            self.dirty = true;
                        }
                        ui.label(tr!("Tagen"));
                    });
                })
                .response
                .on_hover_text(tr!("Ältere Zeilen in den Protokollen von fotoSync und fotoLib werden einmal am Tag gelöscht."));
                ui.end_row();
            });
        });
        style::section(ui, tr!("Ereignisse"), |ui| {
            ui.horizontal(|ui| {
                ui.label(trn!(
                    self.cfg.event_history.len(),
                    "{n} gespeicherter Ereignisname für die Autovervollständigung",
                    "{n} gespeicherte Ereignisnamen für die Autovervollständigung"
                ));
                if !self.cfg.event_history.is_empty() && ui.small_button(tr!("Liste leeren")).clicked() {
                    self.cfg.event_history.clear();
                    self.dirty = true;
                }
            });
        });
    }
}

/// Screenshot-Hook: `FOTOSYNC_PLACEHOLDER_SHOT=list|date` öffnet im Reiter „Ziel & Benennung“
/// (`--ui settings --tab naming`) die Platzhalter-Liste bzw. den Datums-Assistenten des Felds
/// „Fotos“; aufgenommen wird mit `FOTOSYNC_SHOT=<png>`.
fn placeholder_shot(ctx: &egui::Context) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    let Ok(what) = std::env::var("FOTOSYNC_PLACEHOLDER_SHOT") else { return };
    if FRAMES.fetch_add(1, Ordering::SeqCst) == 5 {
        fotocore::ui_kit::open_placeholder_list(ctx, PHOTO_FIELD, what == "date");
    }
}

impl Settings {
    /// Abschnitt „Testmodus“ (nur mit `--fresh`): SD-Karten freigeben, Testordner zeigen.
    fn section_testmode(&mut self, ui: &mut egui::Ui) {
        let Some(root) = fotocore::testmode::root() else { return };
        style::section(ui, tr!("Testmodus"), |ui| {
            ui.label(tr!("fotoSync läuft wie beim ersten Start mit eigenen Daten in {dir}.", dir = root.display()));
            let mut on = fotocore::testmode::cards_allowed();
            if ui
                .checkbox(&mut on, tr!("SD-Karten im Testmodus verarbeiten"))
                .on_hover_text(tr!("Aus: eingesteckte SD-Karten werden im Testmodus nicht angefasst. An: wie im echten Betrieb – Kopieren in den Katalogordner des Testmodus und Löschen auf der Karte nach Rückfrage."))
                .changed()
                && let Err(e) = fotocore::testmode::set_cards_allowed(on)
            {
                self.message = Some((tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), false));
            }
            style::hint(ui, tr!("Backups gibt es im Testmodus nur, wenn sie hier eingerichtet werden."));
        });
    }

    /// Abschnitt „Programm-Updates“ im Reiter Allgemein. Geprüft und installiert wird vom
    /// Hintergrunddienst; hier stehen nur Stand, Einstellungen und Anforderungen.
    fn section_update(&mut self, ui: &mut egui::Ui) {
        use fotocore::update::{self, Request, Status};
        let st = Status::load();
        style::section(ui, tr!("Programm-Updates"), |ui| {
            ui.label(tr!("Installierte Version: {v}", v = update::VERSION));
            if let Some(v) = st.newer_available() {
                ui.horizontal(|ui| {
                    style::dot(ui, WARN);
                    ui.label(RichText::new(tr!("Version {v} ist verfügbar.", v)).strong());
                    if !st.url.is_empty() && ui.link(tr!("Versionshinweise")).on_hover_text(&st.url).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&st.url));
                    }
                });
                if !st.notes.trim().is_empty() {
                    egui::ScrollArea::vertical().id_salt("update-notes").max_height(120.0).show(ui, |ui| {
                        ui.label(RichText::new(st.notes.trim()).color(MUTED));
                    });
                }
            } else if st.checked_at > 0 && st.error.is_empty() {
                ui.horizontal(|ui| {
                    style::dot(ui, OK);
                    ui.label(tr!("Aktuell (zuletzt geprüft {time})", time = fmt_time(st.checked_at)));
                });
            }
            if !st.activity.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(fotocore::i18n::t(&st.activity));
                });
            }
            if !st.error.is_empty() {
                ui.colored_label(ERR, &st.error);
            }
            if !st.blocked.is_empty() {
                ui.colored_label(WARN, tr!("Automatischer Austausch nicht möglich: {why}", why = &st.blocked));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let idle = st.activity.is_empty();
                if ui.add_enabled(idle, egui::Button::new(tr!("Jetzt suchen"))).on_hover_text(tr!("Fragt GitHub nach einer neuen Version.")).clicked() {
                    self.update_request(Request::Check);
                }
                if st.newer_available().is_some()
                    && ui
                        .add_enabled(idle, style::primary(tr!("Jetzt installieren")))
                        .on_hover_text(tr!(
                            "Lädt das Update, prüft die SHA-256-Prüfsumme und tauscht die Programmdateien. Läuft gerade ein Sync oder Backup, \
                             wird bis zu dessen Ende gewartet. fotoSync startet danach neu."
                        ))
                        .clicked()
                {
                    self.update_request(Request::Install);
                }
            });
            ui.add_space(4.0);
            self.dirty |= ui.checkbox(&mut self.cfg.update_check, tr!("Täglich nach Updates suchen")).changed();
            self.dirty |= ui
                .checkbox(&mut self.cfg.update_auto, tr!("Updates automatisch installieren"))
                .on_hover_text(tr!(
                    "Ohne Rückfrage installieren, sobald kein Sync und kein Backup läuft. Sonst meldet fotoSync das Update und wartet \
                     auf „Jetzt installieren“."
                ))
                .changed();
        });
    }

    fn update_request(&mut self, r: fotocore::update::Request) {
        if let Err(e) = fotocore::update::request(r) {
            self.message = Some((tr!("Anforderung fehlgeschlagen: {e}", e), false));
        } else {
            self.message = Some((tr!("Angefordert – fotoSync kümmert sich im Hintergrund darum.").into(), true));
        }
    }
}

impl eframe::App for Settings {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        crate::style::debug_shot(ui.ctx());
        placeholder_shot(ui.ctx());
        if fotocore::i18n::poll() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Title(fotocore::testmode::title(fotocore::i18n::t(TITLE))));
            ui.ctx().request_repaint();
        }
        if self.last_refresh.elapsed() > Duration::from_secs(3) {
            self.refresh();
        }
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_secs(3));
        if self.logo.is_none() {
            self.logo = Some(style::logo_texture(&ctx));
        }

        let logo = self.logo.clone().expect("Logo");
        fotocore::ui_kit::test_mode_banner(ui);
        let mut tab = self.tab;
        style::header(ui, &logo, "fotoSync", tr!("SD-Karten-Import und Katalog-Backup"), &mut tab, &Tab::ALL);
        self.tab = tab;
        let backup_msg = if self.tab == Tab::Backup { self.backup.message.clone() } else { None };
        let msg = match backup_msg.as_ref().or(self.message.as_ref()) {
            Some((m, ok)) => Some((m.clone(), if *ok { OK } else { ERR })),
            None if self.dirty || self.backup.dirty() => Some((tr!("Nicht gespeicherte Änderungen").to_string(), WARN)),
            None => None,
        };
        let mut save = false;
        style::footer(ui, msg.as_ref().map(|(m, c)| (m.as_str(), *c)), |ui| {
            if ui.button(tr!("Schließen")).clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            if ui.add(style::primary(tr!("Speichern"))).clicked() {
                save = true;
            }
        });
        if save {
            self.backup.message = None;
            self.save();
        }
        let scroll = self.tab != Tab::History;
        style::body(ui, scroll, |ui| match self.tab {
            Tab::Overview => self.tab_overview(ui),
            Tab::History => {
                ui.horizontal(|ui| style::subtabs(ui, &mut self.history_tab, &[(HistoryTab::Sync, tk!("SD-Karten-Sync")), (HistoryTab::Backup, tk!("Backups"))]));
                ui.add_space(10.0);
                match self.history_tab {
                    HistoryTab::Sync => self.tab_history(ui),
                    HistoryTab::Backup => self.backup.show_history(ui),
                }
            }
            Tab::Backup => self.backup.show(ui),
            Tab::Cards => {
                ui.horizontal(|ui| style::subtabs(ui, &mut self.cards_tab, &[(CardsTab::Cards, tk!("Karten")), (CardsTab::Naming, tk!("Ziel & Benennung"))]));
                ui.add_space(10.0);
                match self.cards_tab {
                    CardsTab::Cards => self.tab_cards(ui),
                    CardsTab::Naming => self.tab_naming(ui),
                }
            }
            Tab::General => self.tab_general(ui),
        });
        if self.dirty && self.message.as_ref().is_some_and(|m| m.1 && m.0 == tr!("Gespeichert.")) {
            self.message = None;
        }
    }
}
