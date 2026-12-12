//! Backups von fotoSync in fotoLib: Fenster „Backups“ (Jobs mit Status und letztem Lauf,
//! anlegen, bearbeiten, entfernen, „Backup jetzt starten“) und der Eintrag
//! „Zu Backup hinzufügen ▸ <Job>“ im Kontextmenü des Ordnerbaums.
//!
//! Die Jobs stehen in der fotoSync-Konfiguration ([`fotocore::sync_config`]); geändert wird
//! sie immer mit `Config::update`. Der fotoSync-Dienst liest sie bei jeder Backup-Prüfung neu
//! (spätestens nach einer Minute, bei „Backup jetzt starten“ sofort). Eine Backup-Platte, die
//! noch keine fotoSync-Kennung hat, verknüpft der Dienst beim nächsten Erkennen selbst
//! (`bind_drive_letter`) – fotoLib schreibt nie auf Backup-Platten.
//!
//! Bildschirmfotos zur Prüfung: `FOTORATING_BACKUP_SHOTS=<ordner>` (optional
//! `FOTORATING_BACKUP_SHOTS_FOLDER=<ordner aus der Library>`) öffnet nacheinander das
//! Kontextmenü eines Ordners samt Untermenü, ordnet den Ordner per (simuliertem) Klick dem
//! ersten Job zu und zeigt das Fenster und die Dialoge. Die Klicks werden nur in die Eingabe
//! von fotoLib eingespeist (`raw_input_hook`), Maus und Tastatur bleiben unberührt.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Pos2, Rect, RichText};
use fotocore::backup_state::{self as bs, DriveInfo, Live, RunInfo};
use fotocore::sync_config::{self as sc, BackupPair, Config, Covered};
use fotocore::theme::{font, space};
use fotocore::tr;

use super::App;
use crate::style as st;

/// Zustand des Backup-Fensters.
#[derive(Default)]
pub(super) struct BackupUi {
    pub open: bool,
    jobs: Vec<BackupPair>,
    infos: HashMap<String, RunInfo>,
    live: Option<Live>,
    drives: Vec<DriveInfo>,
    /// Läuft der fotoSync-Dienst (MCP-Port erreichbar)?
    service: bool,
    loaded: Option<Instant>,
    edit: Option<JobEdit>,
    /// Job, dessen Entfernen bestätigt werden soll
    confirm_remove: Option<String>,
    message: Option<(String, bool)>,
    /// „Backup jetzt“ angefordert (bis der Dienst die Anforderung abholt)
    requested: Option<Instant>,
    shots: Option<Shots>,
}

/// Dialog „Backup-Job bearbeiten“ / „Neuer Backup-Job“.
struct JobEdit {
    pair: BackupPair,
    new: bool,
    /// Gewählte Platte (Laufwerkswurzel); None = bisherige Platte behalten
    drive_root: Option<String>,
    error: Option<String>,
}

/// Bildschirmfoto-Lauf (siehe Moduldoku).
struct Shots {
    dir: PathBuf,
    folder: Option<PathBuf>,
    step: usize,
    at: Instant,
    taken: bool,
    /// Kontextmenü an dieser Stelle zeigen
    menu_at: Option<Pos2>,
    /// Flächen der eigenen Menüeinträge (zum Ansteuern)
    rects: HashMap<String, Rect>,
    /// Versuche, den Job im Untermenü anzuklicken
    tries: u32,
    /// Job, dem der Ordner zugeordnet werden soll
    job: Option<String>,
    /// Eingaben je Frame (in `raw_input_hook` eingespeist)
    input: VecDeque<Vec<egui::Event>>,
}

fn local(ts: i64, fmt: &str) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&chrono::Local).format(fmt).to_string()).unwrap_or_default()
}

fn service_running() -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], fotomcp::PORT_FOTOSYNC));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

fn folder_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string())
}

impl BackupUi {
    pub fn new() -> BackupUi {
        BackupUi {
            shots: std::env::var_os("FOTORATING_BACKUP_SHOTS").map(|d| Shots {
                dir: PathBuf::from(d),
                folder: std::env::var_os("FOTORATING_BACKUP_SHOTS_FOLDER").map(PathBuf::from),
                step: 0,
                at: Instant::now(),
                taken: false,
                menu_at: None,
                rects: HashMap::new(),
                input: VecDeque::new(),
                tries: 0,
                job: None,
            }),
            ..Default::default()
        }
    }

    /// Jobs (und bei offenem Fenster den Stand) neu lesen – höchstens alle 2 s.
    fn refresh(&mut self, force: bool) {
        if !force && self.loaded.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.loaded = Some(Instant::now());
        // Ohne fotoSync-Konfiguration gibt es keine Jobs (nicht anlegen)
        self.jobs = if sc::config_path().exists() { Config::load().map(|c| c.backups).unwrap_or_default() } else { Vec::new() };
        if self.open {
            let ids: Vec<String> = self.jobs.iter().map(|p| p.id.clone()).collect();
            self.infos = bs::read_run_infos(&ids).into_iter().collect();
            self.live = bs::read_live();
            self.drives = bs::list_drives();
            self.service = service_running();
            if self.requested.is_some_and(|t| !bs::now_request_path().exists() || t.elapsed() > Duration::from_secs(30)) {
                self.requested = None;
            }
        }
    }

    fn drive_of(&self, p: &BackupPair) -> Option<&DriveInfo> {
        if p.drive_id.is_empty() {
            let want = format!("{}\\", p.bind_drive_letter.trim_end_matches('\\')).to_ascii_uppercase();
            return self.drives.iter().find(|d| !p.bind_drive_letter.is_empty() && d.root.eq_ignore_ascii_case(&want));
        }
        self.drives.iter().find(|d| d.id.as_deref() == Some(p.drive_id.as_str()))
    }

    fn running(&self) -> Option<&Live> {
        self.live.as_ref().filter(|l| l.running)
    }
}

/// Job speichern (anlegen oder ersetzen) – nur dieser Job wird geändert.
fn save_job(pair: &BackupPair) -> anyhow::Result<()> {
    let pair = pair.clone();
    Config::update(|c| match c.backups.iter_mut().find(|p| p.id == pair.id) {
        Some(p) => *p = pair.clone(),
        None => {
            c.backups.push(pair.clone());
            c.backup_setup_offered = true;
        }
    })?;
    Ok(())
}

fn validate(p: &BackupPair, drive: Option<&DriveInfo>, others: &[BackupPair], has_drive: bool) -> Result<(), String> {
    if p.name.trim().is_empty() {
        return Err(tr!("Bitte einen Namen eingeben.").into());
    }
    if p.source.trim().is_empty() || !Path::new(p.source.trim()).is_dir() {
        return Err(tr!("Quellordner „{path}“ existiert nicht.", path = p.source.trim()));
    }
    if !has_drive {
        return Err(tr!("Bitte eine Backup-Platte wählen.").into());
    }
    let t = p.target_folder.trim().trim_matches('\\');
    if t.is_empty() || t.contains(':') || t.split('\\').any(|s| s == ".." || s == ".") {
        return Err(tr!("Zielordner muss ein Ordner auf der Platte sein, z. B. „FotoBackup\\Catalog“.").into());
    }
    if let Some(d) = drive {
        let target = PathBuf::from(format!("{}{t}", d.root));
        for (_, r) in p.roots() {
            if sc::within(&target, &r) || sc::within(&r, &target) {
                return Err(tr!("„{path}“ und das Ziel dürfen nicht ineinander liegen.", path = r.display()));
            }
        }
        if others.iter().any(|o| o.id != p.id && !o.drive_id.is_empty() && d.id.as_deref() == Some(o.drive_id.as_str()) && o.target_folder.trim_matches('\\').eq_ignore_ascii_case(t)) {
            return Err(tr!("Dieses Ziel nutzt bereits ein anderer Backup-Job.").into());
        }
    }
    Ok(())
}

impl App {
    // -----------------------------------------------------------------------
    // Kontextmenü im Ordnerbaum
    // -----------------------------------------------------------------------

    /// Einträge „Zu Backup hinzufügen ▸“ im Kontextmenü eines Ordners.
    pub(super) fn backup_folder_menu(&mut self, ui: &mut egui::Ui, path: &Path) {
        self.backup.refresh(false);
        let jobs = self.backup.jobs.clone();
        let covered: Vec<(String, Covered)> = jobs.iter().filter_map(|j| j.covers(path).map(|c| (j.name.clone(), c))).collect();
        let title = if covered.is_empty() { tr!("💾 Zu Backup hinzufügen").to_string() } else { tr!("💾 Zu Backup hinzufügen  ✔ {n}", n = covered.len()) };
        let hover = if covered.is_empty() {
            tr!("Ordner samt Unterordnern zusätzlich in einem fotoSync-Backup sichern").to_string()
        } else {
            let names: Vec<String> = covered.iter().map(|(n, _)| tr!("„{n}“", n)).collect();
            tr!("Wird schon gesichert von {names}", names = names.join(", "))
        };
        let r = ui
            .menu_button(title, |ui| {
                ui.set_min_width(260.0);
                if jobs.is_empty() {
                    ui.label(RichText::new(tr!("Noch keine Backup-Jobs")).color(st::FAINT));
                }
                for j in &jobs {
                    let state = j.covers(path);
                    let label = match &state {
                        Some(_) => format!("✔ {}", j.name),
                        None => format!("    {}", j.name),
                    };
                    let resp = match &state {
                        Some(Covered::Source) => ui
                            .add_enabled(false, egui::Button::new(label))
                            .on_disabled_hover_text(tr!("Liegt in der Quelle {source} – wird schon gesichert", source = j.source)),
                        Some(Covered::Folder(f)) => ui
                            .add_enabled(false, egui::Button::new(label))
                            .on_disabled_hover_text(tr!("Wird schon gesichert (über {f})", f)),
                        None => ui.button(label).on_hover_text(tr!("Quelle: {source}\nZiel: {drive} {folder}", source = j.source, drive = j.drive_label, folder = j.target_folder)),
                    };
                    if let Some(s) = &mut self.backup.shots {
                        s.rects.insert(format!("job:{}", j.id), resp.rect);
                    }
                    if resp.clicked() {
                        self.add_folder_to_job(&j.id, path);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button(tr!("Neuer Backup-Job …")).on_hover_text(tr!("Backup-Job mit diesem Ordner als Quelle anlegen")).clicked() {
                    self.backup.open = true;
                    self.new_job_dialog(Some(path));
                    ui.close();
                }
                if ui.button(tr!("Backups verwalten …")).clicked() {
                    self.backup.open = true;
                    self.backup.refresh(true);
                    ui.close();
                }
            })
            .response
            .on_hover_text(hover);
        if let Some(s) = &mut self.backup.shots {
            s.rects.insert("submenu".into(), r.rect);
        }
    }

    fn add_folder_to_job(&mut self, id: &str, path: &Path) {
        let mut result: Result<(), String> = Err(tr!("Backup-Job nicht gefunden").into());
        let mut name = String::new();
        let saved = Config::update(|c| {
            if let Some(p) = c.backups.iter_mut().find(|p| p.id == id) {
                name = p.name.clone();
                result = p.add_folder(path);
            }
        });
        match (saved, result) {
            (Ok(_), Ok(())) => self.set_status(
                tr!("„{folder}“ wird jetzt im Backup „{name}“ gesichert (ab dem nächsten Lauf)", folder = folder_name(path), name),
                false,
            ),
            (Ok(_), Err(e)) => self.set_status(e, true),
            (Err(e), _) => self.set_status(tr!("Backup-Einstellungen speichern: {e}", e = format!("{e:#}")), true),
        }
        self.backup.refresh(true);
    }

    fn new_job_dialog(&mut self, source: Option<&Path>) {
        self.backup.refresh(true);
        let source = source.map(|p| p.display().to_string()).or_else(|| self.roots.first().map(|p| p.display().to_string())).unwrap_or_default();
        let last = folder_name(Path::new(&source));
        let pair = BackupPair {
            id: sc::new_pair_id(),
            name: if last.is_empty() { "Backup".into() } else { last.clone() },
            target_folder: if last.is_empty() { "FotoBackup".into() } else { format!("FotoBackup\\{last}") },
            source,
            ..Default::default()
        };
        // Genau eine bekannte Backup-Platte angeschlossen? Dann vorschlagen.
        let known: Vec<&DriveInfo> = self.backup.drives.iter().filter(|d| d.id.is_some()).collect();
        let drive_root = (known.len() == 1).then(|| known[0].root.clone());
        self.backup.edit = Some(JobEdit { pair, new: true, drive_root, error: None });
    }

    // -----------------------------------------------------------------------
    // Fenster „Backups“
    // -----------------------------------------------------------------------

    pub(super) fn ui_backup(&mut self, ctx: &egui::Context) {
        self.run_backup_shots(ctx);
        if !self.backup.open {
            return;
        }
        self.backup.refresh(false);
        ctx.request_repaint_after(Duration::from_secs(2));
        let mut open = true;
        let mut action: Option<Action> = None;
        egui::Window::new(tr!("💾 Backups (fotoSync)"))
            .id(egui::Id::unique("backup-window"))
            .open(&mut open)
            .default_size([660.0, 640.0])
            .default_pos([360.0, 90.0])
            .collapsible(false)
            .show(ctx, |ui| action = self.ui_backup_body(ui));
        if !open {
            self.backup.open = false;
        }
        if let Some(a) = action {
            self.backup_action(a);
        }
        self.ui_job_edit(ctx);
        self.ui_job_remove(ctx);
    }

    /// Inhalt der Backup-Einstellungen in ein beliebiges `Ui` (Tab „Backups“ im
    /// Einstellungsfenster, `settings_win.rs`). Die Dialoge dazu zeichnet [`Self::ui_backup_dialogs`].
    pub(super) fn ui_backup_embedded(&mut self, ui: &mut egui::Ui) {
        self.backup.refresh(false);
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        ui.add_space(space::S);
        if let Some(a) = self.ui_backup_body(ui) {
            self.backup_action(a);
        }
    }

    /// Dialoge „Job bearbeiten“ und „Job entfernen“ (für die eingebettete Ansicht).
    pub(super) fn ui_backup_dialogs(&mut self, ctx: &egui::Context) {
        self.ui_job_edit(ctx);
        self.ui_job_remove(ctx);
    }

    fn ui_backup_body(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let b = &self.backup;
        let mut action = None;
        ui.label(
            RichText::new(tr!("fotoSync sichert diese Jobs automatisch, solange die Platte angeschlossen ist. Änderungen übernimmt der Dienst bei der nächsten Prüfung (spätestens nach einer Minute)."))
                .color(st::MUTED),
        );
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            let running = b.running().is_some();
            let busy = running || b.requested.is_some();
            if ui
                .add_enabled(!busy && !b.jobs.is_empty(), egui::Button::new(RichText::new(tr!("▶ Backup jetzt starten")).strong()))
                .on_hover_text(tr!("Alle aktiven Jobs, deren Platte angeschlossen ist"))
                .on_disabled_hover_text(if running { tr!("Es läuft bereits ein Backup") } else { tr!("Angefordert – fotoSync startet gleich") })
                .clicked()
            {
                action = Some(Action::Now);
            }
            if running && ui.button(tr!("■ Abbrechen")).on_hover_text(tr!("Wird beim nächsten Lauf fortgesetzt")).clicked() {
                action = Some(Action::Cancel);
            }
            if ui.button(tr!("+ Neuer Backup-Job …")).clicked() {
                action = Some(Action::New);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if b.service {
                    ui.label(RichText::new(tr!("● fotoSync läuft")).color(st::PICK));
                } else {
                    ui.label(RichText::new(tr!("● fotoSync läuft nicht")).color(st::WARNING))
                        .on_hover_text(tr!("Ohne den Dienst wird nicht gesichert – fotoSync starten"));
                }
            });
        });
        if let Some(l) = b.running() {
            ui.add_space(space::XS);
            let wait = if l.paused { tr!(" (wartet auf SD-Sync)") } else { "" };
            ui.label(RichText::new(tr!("⟳ Läuft: {name} – {text}{wait}", name = l.name, text = l.text, wait)).color(st::INFO));
        } else if b.requested.is_some() {
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Angefordert – fotoSync startet das Backup in wenigen Sekunden")).color(st::INFO));
        }
        if let Some((m, ok)) = &b.message {
            ui.add_space(space::XS);
            ui.label(RichText::new(m).color(if *ok { st::PICK } else { st::REJECT }));
        }
        ui.add_space(space::S);
        ui.separator();
        if b.jobs.is_empty() {
            ui.add_space(space::M);
            ui.label(RichText::new(tr!("Noch keine Backup-Jobs. „+ Neuer Backup-Job …“ legt einen an – oder im Ordnerbaum per Rechtsklick „Zu Backup hinzufügen“.")).color(st::FAINT));
            return action;
        }
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            for j in &b.jobs {
                let info = b.infos.get(&j.id).cloned().unwrap_or_default();
                let drive = b.drive_of(j);
                let live = b.running().filter(|l| l.pair == j.id);
                egui::Frame::new().fill(st::SURFACE).corner_radius(6).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (dot, state) = if !j.enabled {
                            (st::FAINT, tr!("deaktiviert").to_string())
                        } else if live.is_some() {
                            (st::INFO, tr!("läuft").into())
                        } else if info.last_end == 0 {
                            (st::FAINT, tr!("noch nicht gesichert").into())
                        } else if info.incomplete().is_some() {
                            (st::WARNING, tr!("nicht fertig").into())
                        } else if info.ok {
                            (st::PICK, "OK".into())
                        } else {
                            (st::REJECT, tr!("Probleme").into())
                        };
                        ui.label(RichText::new("●").color(dot));
                        ui.label(RichText::new(&j.name).font(st::semibold(font::BODY + 1.0)));
                        ui.label(RichText::new(state).color(dot));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(tr!("Entfernen …")).clicked() {
                                action = Some(Action::Remove(j.id.clone()));
                            }
                            if ui.button(tr!("Bearbeiten …")).clicked() {
                                action = Some(Action::Edit(j.id.clone()));
                            }
                        });
                    });
                    let disk = match drive {
                        Some(d) if j.drive_id.is_empty() => {
                            RichText::new(tr!("{root}{folder}  ·  wird bei der nächsten Prüfung als Backup-Platte eingerichtet", root = d.root, folder = j.target_folder)).color(st::WARNING)
                        }
                        Some(d) => RichText::new(tr!("{root}{folder}  ·  angeschlossen", root = d.root, folder = j.target_folder)).color(st::TEXT),
                        None if j.drive_id.is_empty() && !j.bind_drive_letter.is_empty() => {
                            RichText::new(tr!("wartet auf Platte {drive} ({folder})", drive = j.bind_drive_letter, folder = j.target_folder)).color(st::WARNING)
                        }
                        None => RichText::new(tr!("{drive} · {folder}  ·  nicht angeschlossen", drive = if j.drive_label.is_empty() { tr!("Platte") } else { &j.drive_label }, folder = j.target_folder)).color(st::MUTED),
                    };
                    egui::Grid::new(("job", &j.id)).num_columns(2).spacing([space::M, 2.0]).show(ui, |ui| {
                        ui.label(RichText::new(tr!("Quelle")).color(st::MUTED));
                        ui.label(&j.source);
                        ui.end_row();
                        if !j.folders.is_empty() {
                            ui.label(RichText::new(tr!("Weitere Ordner")).color(st::MUTED));
                            ui.vertical(|ui| {
                                for f in &j.folders {
                                    ui.horizontal(|ui| {
                                        ui.label(f);
                                        if ui.small_button("✕").on_hover_text(tr!("Nicht mehr sichern – die Kopien wandern beim nächsten Lauf nach „_entfernt“")).clicked() {
                                            action = Some(Action::RemoveFolder(j.id.clone(), f.clone()));
                                        }
                                    });
                                }
                            });
                            ui.end_row();
                        }
                        ui.label(RichText::new(tr!("Ziel")).color(st::MUTED));
                        ui.label(disk);
                        ui.end_row();
                        ui.label(RichText::new(tr!("Letzter Lauf")).color(st::MUTED));
                        if let Some(l) = live {
                            ui.label(RichText::new(&l.text).color(st::INFO));
                        } else if info.last_end > 0 {
                            ui.label(format!("{} · {}", local(info.last_end, tr!("%d.%m.%Y %H:%M")), info.summary));
                        } else {
                            ui.label(RichText::new("–").color(st::FAINT));
                        }
                        ui.end_row();
                        if info.files > 0 {
                            ui.label(RichText::new(tr!("Gesichert")).color(st::MUTED));
                            ui.label(tr!("{n} Dateien · {size}", n = info.files, size = bs::format_bytes(info.bytes)));
                            ui.end_row();
                        }
                        ui.label(RichText::new(tr!("Library-DB")).color(st::MUTED));
                        let db = if !j.library_db {
                            RichText::new(tr!("wird nicht mitgesichert")).color(st::FAINT)
                        } else if !info.db_backup_error.is_empty() {
                            RichText::new(&info.db_backup_error).color(st::WARNING)
                        } else if info.db_backup_at > 0 {
                            RichText::new(tr!("{when} · {file} · bis zu {keep} Stände", when = local(info.db_backup_at, tr!("%d.%m.%Y %H:%M")), file = info.db_backup, keep = j.library_db_keep))
                        } else {
                            RichText::new(tr!("noch nicht gesichert · bis zu {keep} Stände", keep = j.library_db_keep)).color(st::FAINT)
                        };
                        ui.label(db).on_hover_text(tr!(
                            "Kopie der Library-Datenbank (Alben, Personen, Gesichter, Bewertungs-Zwischenspeicher …) in „{folder}\\{dir}“ – ohne ausgeblendete Inhalte. Neue Kopie nur, wenn sich die Datenbank geändert hat.",
                            folder = j.target_folder,
                            dir = fotocore::library_backup::DB_DIR
                        ));
                        ui.end_row();
                        if live.is_none()
                            && let Some(why) = info.incomplete()
                        {
                            ui.label(RichText::new(tr!("Nicht fertig")).color(st::WARNING));
                            let p = info.pending_text();
                            ui.label(RichText::new(if p.is_empty() { why } else { format!("{why} – {p}") }).color(st::WARNING));
                            ui.end_row();
                        }
                        ui.label(RichText::new(tr!("Zeitplan")).color(st::MUTED));
                        ui.label(
                            RichText::new(tr!(
                                "alle {hours} h · gelöschte Dateien {grace} Tage in „_entfernt“ · Prüfung aller Dateien in {scrub} Tagen",
                                hours = j.interval_hours,
                                grace = j.grace_days,
                                scrub = j.scrub_days
                            ))
                            .color(st::FAINT),
                        );
                        ui.end_row();
                    });
                });
                ui.add_space(space::S);
            }
        });
        action
    }

    fn backup_action(&mut self, a: Action) {
        let b = &mut self.backup;
        match a {
            Action::Now => match bs::request_backup_now() {
                Ok(()) => {
                    b.requested = Some(Instant::now());
                    b.message = (!b.service).then(|| (tr!("fotoSync läuft nicht – das Backup startet, sobald der Dienst läuft.").to_string(), false));
                }
                Err(e) => b.message = Some((tr!("Anforderung fehlgeschlagen: {e}", e), false)),
            },
            Action::Cancel => {
                if let Err(e) = bs::request_cancel() {
                    b.message = Some((tr!("Abbrechen fehlgeschlagen: {e}", e), false));
                }
            }
            Action::New => self.new_job_dialog(None),
            Action::Edit(id) => {
                if let Some(p) = b.jobs.iter().find(|p| p.id == id) {
                    b.edit = Some(JobEdit { pair: p.clone(), new: false, drive_root: None, error: None });
                }
            }
            Action::Remove(id) => b.confirm_remove = Some(id),
            Action::RemoveFolder(id, f) => {
                let r = Config::update(|c| {
                    if let Some(p) = c.backups.iter_mut().find(|p| p.id == id) {
                        p.remove_folder(&f);
                    }
                });
                b.message = Some(match r {
                    Ok(_) => (tr!("{f} wird nicht mehr gesichert", f), true),
                    Err(e) => (tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), false),
                });
                b.refresh(true);
            }
        }
    }

    fn ui_job_edit(&mut self, ctx: &egui::Context) {
        let Some(e) = &mut self.backup.edit else { return };
        let drives = &self.backup.drives;
        let mut action = 0; // 1 = speichern, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "backup-job-edit", 560.0, false, |ui| {
            ui.label(RichText::new(if e.new { tr!("Neuer Backup-Job") } else { tr!("Backup-Job bearbeiten") }).font(st::semibold(font::TITLE)));
            ui.add_space(space::M);
            let p = &mut e.pair;
            egui::Grid::new("backup-job-grid").num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
                ui.label(tr!("Name"));
                ui.add(fotocore::ui_kit::text_field(&mut p.name).desired_width(400.0));
                ui.end_row();

                ui.label(tr!("Quelle"));
                ui.horizontal(|ui| {
                    ui.add(fotocore::ui_kit::text_field(&mut p.source).desired_width(360.0));
                    if ui.button("…").on_hover_text(tr!("Ordner wählen")).clicked()
                        && let Some(f) = rfd::FileDialog::new().set_title(tr!("Quellordner wählen")).pick_folder()
                    {
                        p.source = f.display().to_string();
                    }
                });
                ui.end_row();

                ui.label(tr!("Weitere Ordner"));
                ui.vertical(|ui| {
                    let mut drop = None;
                    for (i, f) in p.folders.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(f);
                            if ui.small_button("✕").clicked() {
                                drop = Some(i);
                            }
                        });
                    }
                    if let Some(i) = drop {
                        p.folders.remove(i);
                    }
                    if ui.button(tr!("+ Ordner …")).on_hover_text(tr!("Ordner außerhalb der Quelle zusätzlich sichern")).clicked()
                        && let Some(f) = rfd::FileDialog::new().set_title(tr!("Ordner zum Backup hinzufügen")).pick_folder()
                        && let Err(err) = p.add_folder(&f)
                    {
                        e.error = Some(err);
                    }
                    if p.folders.is_empty() {
                        ui.label(RichText::new(tr!("keine – im Ordnerbaum per Rechtsklick „Zu Backup hinzufügen“")).color(st::FAINT));
                    }
                });
                ui.end_row();

                ui.label(tr!("Platte"));
                let current = match &e.drive_root {
                    Some(r) => drives.iter().find(|d| &d.root == r).map(|d| d.text()).unwrap_or_else(|| r.clone()),
                    None if !p.drive_id.is_empty() => {
                        let at = drives.iter().find(|d| d.id.as_deref() == Some(p.drive_id.as_str()));
                        match at {
                            Some(d) => tr!("{drive} (angeschlossen)", drive = d.text()),
                            None => tr!("{drive} (nicht angeschlossen)", drive = if p.drive_label.is_empty() { tr!("bisherige Platte") } else { &p.drive_label }),
                        }
                    }
                    None if !p.bind_drive_letter.is_empty() => tr!("Laufwerk {drive} (wird beim Anschließen verknüpft)", drive = p.bind_drive_letter),
                    None => tr!("bitte wählen …").into(),
                };
                egui::ComboBox::from_id_salt("backup-drive").width(400.0).selected_text(current).show_ui(ui, |ui| {
                    for d in drives {
                        let mut text = d.text();
                        if d.id.is_some() {
                            text.push_str(tr!("  · Backup-Platte"));
                        }
                        if ui.selectable_label(e.drive_root.as_deref() == Some(&d.root), text).clicked() {
                            e.drive_root = Some(d.root.clone());
                        }
                    }
                    if drives.is_empty() {
                        ui.label(RichText::new(tr!("Keine externe Platte angeschlossen")).color(st::FAINT));
                    }
                });
                ui.end_row();

                ui.label(tr!("Zielordner"));
                ui.add(fotocore::ui_kit::text_field(&mut p.target_folder).hint_text("FotoBackup\\Catalog").desired_width(400.0));
                ui.end_row();

                ui.label(tr!("Aktiv"));
                ui.checkbox(&mut p.enabled, tr!("automatisch sichern"));
                ui.end_row();

                ui.label(tr!("Intervall"));
                ui.add(egui::DragValue::new(&mut p.interval_hours).range(1..=168).suffix(" h"));
                ui.end_row();

                ui.label(tr!("Wartefrist"));
                ui.add(egui::DragValue::new(&mut p.grace_days).range(0..=3650).suffix(tr!(" Tage")))
                    .on_hover_text(tr!("So lange bleiben im Katalog gelöschte Dateien im Backup unter „_entfernt“"));
                ui.end_row();

                ui.label(tr!("Prüfzyklus"));
                ui.add(egui::DragValue::new(&mut p.scrub_days).range(1..=3650).suffix(tr!(" Tage")))
                    .on_hover_text(tr!("In diesem Zeitraum wird jede gesicherte Datei einmal nachgelesen und geprüft"));
                ui.end_row();

                ui.label(tr!("Schutzgrenze"));
                ui.add(egui::DragValue::new(&mut p.max_removal_percent).range(0..=100).suffix(" %"))
                    .on_hover_text(tr!("Fehlen mehr Dateien als dieser Anteil, wird nichts entfernt (z. B. Katalog nicht vollständig erreichbar)"));
                ui.end_row();

                ui.label(tr!("Library-DB"));
                ui.checkbox(&mut p.library_db, tr!("Library-Datenbank mitsichern")).on_hover_text(tr!(
                    "Bei jedem Lauf eine geprüfte Kopie der Library-Datenbank in „{dir}“ im Zielordner ablegen (nur wenn sie sich geändert hat). Ausgeblendete Ordner, Alben und Personen werden daraus entfernt.",
                    dir = fotocore::library_backup::DB_DIR
                ));
                ui.end_row();

                ui.label(tr!("Stände"));
                ui.add_enabled(p.library_db, egui::DragValue::new(&mut p.library_db_keep).range(1..=100).suffix(tr!(" Kopien")))
                    .on_hover_text(tr!("So viele Kopien der Datenbank bleiben im Ziel; ältere werden gelöscht (nur die eigenen Datenbank-Kopien, nie Fotos)"));
                ui.end_row();
            });
            if let Some(err) = &e.error {
                ui.add_space(space::S);
                ui.label(RichText::new(err).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("Speichern")).strong()).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.apply_job_edit(),
            2 => self.backup.edit = None,
            _ => {}
        }
    }

    fn apply_job_edit(&mut self) {
        let b = &mut self.backup;
        let Some(e) = &mut b.edit else { return };
        let drive = match &e.drive_root {
            Some(r) => b.drives.iter().find(|d| &d.root == r),
            None => b.drives.iter().find(|d| !e.pair.drive_id.is_empty() && d.id.as_deref() == Some(e.pair.drive_id.as_str())),
        };
        let has_drive = e.drive_root.is_some() || !e.pair.drive_id.is_empty() || !e.pair.bind_drive_letter.is_empty();
        if let Err(err) = validate(&e.pair, drive, &b.jobs, has_drive) {
            e.error = Some(err);
            return;
        }
        let mut p = e.pair.clone();
        p.name = p.name.trim().to_string();
        p.source = sc::clean_folder(&p.source);
        p.target_folder = p.target_folder.trim().trim_matches('\\').to_string();
        if let (Some(root), Some(d)) = (&e.drive_root, drive) {
            let label = if d.label.is_empty() { root.trim_end_matches('\\').to_string() } else { d.label.clone() };
            match &d.id {
                // Schon eine Backup-Platte: direkt verknüpfen
                Some(id) => {
                    p.drive_id = id.clone();
                    p.bind_drive_letter.clear();
                }
                // Neue Platte: fotoSync markiert und verknüpft sie beim nächsten Erkennen
                None => {
                    p.drive_id.clear();
                    p.bind_drive_letter = root.trim_end_matches('\\').to_string();
                }
            }
            p.drive_label = label;
        }
        match save_job(&p) {
            Ok(()) => {
                b.message = Some((
                    if p.drive_id.is_empty() {
                        tr!("„{name}“ gespeichert. fotoSync richtet die Platte {drive} ein und startet das Backup, sobald es sie erkennt.", name = p.name, drive = p.bind_drive_letter)
                    } else {
                        tr!("„{name}“ gespeichert. fotoSync übernimmt die Änderung bei der nächsten Prüfung.", name = p.name)
                    },
                    true,
                ));
                b.edit = None;
                b.refresh(true);
            }
            Err(err) => e.error = Some(tr!("Speichern fehlgeschlagen: {e}", e = format!("{err:#}"))),
        }
    }

    fn ui_job_remove(&mut self, ctx: &egui::Context) {
        let Some(id) = self.backup.confirm_remove.clone() else { return };
        let Some(job) = self.backup.jobs.iter().find(|p| p.id == id).cloned() else {
            self.backup.confirm_remove = None;
            return;
        };
        let mut action = 0;
        fotocore::ui_kit::dialog(ctx, "backup-job-remove", 460.0, false, |ui| {
            ui.label(RichText::new(tr!("Backup-Job „{name}“ entfernen?", name = job.name)).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            ui.label(tr!("fotoSync sichert diesen Job danach nicht mehr."));
            ui.label(RichText::new(tr!("Bereits gesicherte Dateien auf der Backup-Platte bleiben unverändert.")).strong());
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("Entfernen")).strong().color(st::REJECT)).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        if action == 0 {
            return;
        }
        self.backup.confirm_remove = None;
        if action == 1 {
            let r = Config::update(|c| c.backups.retain(|p| p.id != id));
            self.backup.message = Some(match r {
                Ok(_) => (tr!("„{name}“ entfernt", name = job.name), true),
                Err(e) => (tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")), false),
            });
            self.backup.refresh(true);
        }
    }

    // -----------------------------------------------------------------------
    // Bildschirmfotos (FOTORATING_BACKUP_SHOTS)
    // -----------------------------------------------------------------------

    /// Eingaben des Bildschirmfoto-Laufs einspeisen (nur in fotoLib, nicht ins System).
    pub(super) fn backup_shot_input(&mut self, raw: &mut egui::RawInput) {
        if let Some(s) = &mut self.backup.shots
            && let Some(ev) = s.input.pop_front()
        {
            raw.events.extend(ev);
        }
    }

    fn run_backup_shots(&mut self, ctx: &egui::Context) {
        if self.backup.shots.as_ref().is_some_and(|s| s.folder.is_none()) {
            // Ordner zum Zeigen (einmal festlegen): vorgegeben, sonst der erste Library-Ordner,
            // den noch kein Job sichert
            self.backup.refresh(false);
            let f = self.folders.iter().map(|f| f.path.clone()).find(|p| !self.backup.jobs.iter().any(|j| j.covers(p).is_some()));
            if let Some(s) = &mut self.backup.shots {
                s.folder = f;
            }
        }
        let Some(s) = &self.backup.shots else { return };
        ctx.request_repaint();
        let folder = s.folder.clone();
        // Kontextmenü (dieselbe Funktion wie beim Rechtsklick) an fester Stelle zeigen
        if let (Some(pos), Some(path)) = (s.menu_at, folder.clone()) {
            let own = self.folders.iter().find(|f| f.path == path).map(|f| f.groups).unwrap_or(1);
            egui::Popup::new(egui::Id::unique("backup-shot-menu"), ctx.clone(), egui::PopupAnchor::Position(pos), egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("backup-shot-layer")))
                .kind(egui::PopupKind::Menu)
                .layout(egui::Layout::top_down_justified(egui::Align::Min))
                .style(egui::containers::menu::menu_style)
                .open(true)
                .show(|ui| self.folder_menu(ui, &path, own, None));
        }
        let Some(s) = &mut self.backup.shots else { return };
        // Schritte: (Wartezeit ms, Bildschirmfoto nach der Wartezeit); danach die Aktion
        const STEPS: [(u64, &str); 7] = [
            (4000, ""),
            (700, ""),
            (1500, "1-kontextmenue"),
            (900, ""),
            (1500, "2-backup-jobs"),
            (1200, "3-job-bearbeiten"),
            (1200, "4-neuer-job"),
        ];
        let Some(&(wait, name)) = STEPS.get(s.step) else { return };
        let wait = Duration::from_millis(wait);
        if !s.taken && s.at.elapsed() > wait {
            if !name.is_empty() {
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
        if !(s.taken && s.at.elapsed() > wait + Duration::from_millis(if name.is_empty() { 0 } else { 700 })) {
            return;
        }
        let step = s.step;
        s.step += 1;
        s.at = Instant::now();
        s.taken = false;
        let target = |s: &Shots, key: &str| s.rects.get(key).map(|r| r.center());
        match step {
            // Kontextmenü des Ordners öffnen
            0 => s.menu_at = Some(Pos2::new(240.0, 220.0)),
            // Über „Zu Backup hinzufügen“ fahren – das Untermenü geht auf
            1 => {
                if let Some(p) = target(s, "submenu") {
                    s.input.push_back(vec![egui::Event::PointerMoved(p)]);
                }
            }
            // Ersten Job, der den Ordner noch nicht sichert, anklicken
            2 => {
                let id = self.backup.jobs.iter().find(|j| folder.as_ref().is_some_and(|f| j.covers(f).is_none())).map(|j| j.id.clone());
                let Some(s) = &mut self.backup.shots else { return };
                if s.job.is_none() {
                    s.job = id;
                }
                if let Some(pos) = s.job.clone().and_then(|id| target(s, &format!("job:{id}"))) {
                    let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                    // Zwischen Bewegen, Drücken und Loslassen je ein paar Frames Ruhe
                    for ev in [vec![egui::Event::PointerMoved(pos)], vec![], vec![], vec![button(true)], vec![], vec![button(false)], vec![]] {
                        s.input.push_back(ev);
                    }
                }
            }
            // Zugeordnet? Sonst noch einmal über das Untermenü versuchen. Dann Menü schließen
            // und das Fenster „Backups“ zeigen.
            3 => {
                self.backup.refresh(true);
                let Some(s) = &mut self.backup.shots else { return };
                let done = folder.as_ref().is_some_and(|f| self.backup.jobs.iter().any(|j| Some(&j.id) == s.job.as_ref() && j.covers(f).is_some()));
                if !done && s.tries < 3 {
                    s.tries += 1;
                    log::warn!("Bildschirmfoto-Lauf: Klick auf den Backup-Job nicht angekommen – Versuch {}", s.tries + 1);
                    s.menu_at = None;
                    s.step = 0;
                    return;
                }
                s.menu_at = None;
                self.backup.open = true;
                self.backup.refresh(true);
            }
            4 => {
                if let Some(id) = self.backup.jobs.first().map(|j| j.id.clone()) {
                    self.backup_action(Action::Edit(id));
                }
            }
            5 => {
                self.backup.edit = None;
                self.new_job_dialog(folder.as_deref());
            }
            _ => {
                self.backup.edit = None;
                self.backup.shots = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

enum Action {
    Now,
    Cancel,
    New,
    Edit(String),
    Remove(String),
    RemoveFolder(String, String),
}

