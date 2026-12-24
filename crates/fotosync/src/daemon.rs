//! Hintergrunddienst: Tray-Icon, Kartenerkennung und Sync-Ablauf.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use crate::card;
use crate::config::{Card, CardMode, Config, DeletePolicy};
use crate::ipc::{CardChoice, FromUi, Recv, ToUi, UiSession};
use fotocore::meta;
use fotocore::{tk, tr, trn};
use crate::sync::{self, Outcome};
use crate::system::{self, format_bytes, notify};

struct Job {
    root: String,
    /// Manuell angestoßen: auch ignorierte Karten werden behandelt.
    manual: bool,
}

enum Status {
    Idle(String),
    Busy(String),
    /// Backup läuft (Text für Menü/Tooltip).
    Backup(String),
    /// Backup ruht (Text für Menü).
    BackupIdle(String),
}

/// Während eines SD-Syncs pausiert das Backup.
static SYNC_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Steckt gerade eine Karte mit DCIM-Ordner? (für „Karte jetzt synchronisieren“ im Menü)
static CARD_PRESENT: AtomicBool = AtomicBool::new(false);
static BACKUP_CANCEL: AtomicBool = AtomicBool::new(false);
static BACKUP_TX: std::sync::OnceLock<Sender<BackupCmd>> = std::sync::OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackupCmd {
    /// Vom Benutzer angestoßen: alle angeschlossenen Backups sofort.
    Now,
    /// Nach einem SD-Sync: neue Dateien sichern.
    AfterSync,
}

fn backup_label(info: &crate::backup::RunInfo) -> String {
    if info.last_end == 0 {
        return tr!("Backup: noch nicht gelaufen").into();
    }
    let t = chrono::DateTime::from_timestamp(info.last_end, 0)
        .map(|d| d.with_timezone(&chrono::Local).format(tr!("%d.%m. %H:%M")).to_string())
        .unwrap_or_default();
    if info.incomplete().is_some() {
        let p = info.pending_text();
        let rest = if p.is_empty() { String::new() } else { format!(" – {p}") };
        return tr!("Backup NICHT FERTIG ({t}){rest}", t, rest);
    }
    let warn = if info.ok { "" } else { " ⚠" };
    trn!(info.files, "Backup {t}: {n} Datei, {size}{warn}", "Backup {t}: {n} Dateien, {size}{warn}", t, size = format_bytes(info.bytes), warn)
}

/// Verknüpft Backup-Paare, die auf ihre Platte unter einem bestimmten Laufwerksbuchstaben
/// warten, sobald dort ein Laufwerk erscheint. `true`, wenn die Konfiguration geändert wurde.
fn bind_pending_drives(cfg: &Config, drives: &[crate::backup::DriveInfo]) -> bool {
    let mut changed = false;
    for p in cfg.backups.iter().filter(|p| p.drive_id.is_empty() && !p.bind_drive_letter.is_empty()) {
        let want = format!("{}\\", p.bind_drive_letter.trim_end_matches('\\').to_ascii_uppercase());
        let Some(d) = drives.iter().find(|d| d.root.eq_ignore_ascii_case(&want)) else { continue };
        match crate::backup::ensure_drive_marker(&d.root) {
            Ok(id) => {
                let label = if d.label.is_empty() { d.root.trim_end_matches('\\').to_string() } else { d.label.clone() };
                let pid = p.id.clone();
                if Config::update(|c| {
                    if let Some(x) = c.backups.iter_mut().find(|x| x.id == pid) {
                        x.drive_id = id.clone();
                        x.drive_label = label.clone();
                        x.bind_drive_letter.clear();
                    }
                })
                .is_ok()
                {
                    log::info!("Backup „{}“: Platte {} ({label}) verknüpft", p.name, d.root);
                    notify(&format!("Backup {}", p.name), &tr!("Platte {root} ({label}) als Backup-Platte eingerichtet – Sicherung startet.", root = &d.root, label));
                    changed = true;
                }
            }
            Err(e) => log::warn!("Backup „{}“: Platte {} nicht markierbar: {e:#}", p.name, d.root),
        }
    }
    changed
}

fn backup_scheduler(rx: Receiver<BackupCmd>, status: Sender<Status>) {
    use crate::backup;
    let mut present: HashSet<String> = HashSet::new();
    // Bereits gemeldete Verbindungsprobleme (Paar + Text), damit nicht jeder Lauf erneut warnt
    let mut link_warned: HashSet<String> = HashSet::new();
    if let Some(mut l) = backup::read_live()
        && l.running
    {
        l.running = false;
        l.ok = false;
        l.text = tr!("Unterbrochen (fotoSync wurde beendet). Wird beim nächsten Lauf fortgesetzt.").into();
        backup::write_live(&l);
    }
    let mut first = true;
    let mut last_eval = Instant::now();
    loop {
        let cmd = if first {
            first = false;
            std::thread::sleep(Duration::from_secs(5));
            None
        } else {
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // „Backup jetzt“ aus dem Backup-Fenster?
                    if std::fs::remove_file(backup::now_request_path()).is_ok() {
                        Some(BackupCmd::Now)
                    } else if last_eval.elapsed() < Duration::from_secs(60) {
                        continue;
                    } else {
                        None
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        };
        last_eval = Instant::now();
        if crate::updater::UPDATING.load(Ordering::SeqCst) {
            continue; // Update tauscht gerade die Programmdateien
        }
        let _ = std::fs::remove_file(backup::cancel_request_path());
        let Ok(mut cfg) = Config::load() else { continue };
        let drives_now = backup::list_drives();
        if bind_pending_drives(&cfg, &drives_now) {
            match Config::load() {
                Ok(c) => cfg = c,
                Err(_) => continue,
            }
        }
        let idx = match backup::Index::open_default() {
            Ok(i) => i,
            Err(e) => {
                log::error!("Backup-Index: {e:#}");
                continue;
            }
        };
        let drives = drives_now;
        let mut label = String::new();
        for pair in cfg.backups.iter().filter(|p| p.enabled && !p.drive_id.is_empty()) {
            let info = idx.run_info(&pair.id);
            let Some(drive) = drives.iter().find(|d| d.id.as_deref() == Some(pair.drive_id.as_str())) else {
                present.remove(&pair.id);
                if label.is_empty() {
                    label = tr!("{label} (Platte nicht angeschlossen)", label = backup_label(&info));
                }
                continue;
            };
            let newly = present.insert(pair.id.clone());
            let age = chrono::Utc::now().timestamp() - info.last_end;
            // Unterbrochene Läufe (Platte getrennt, fotoSync beendet) bald fortsetzen
            let resume = info.should_resume() && age >= 10 * 60;
            let due = cmd.is_some() || newly || resume || age >= pair.interval_hours.max(1) as i64 * 3600;
            if !due {
                if label.is_empty() {
                    label = backup_label(&info);
                }
                continue;
            }
            BACKUP_CANCEL.store(false, Ordering::SeqCst);
            log::info!("Backup „{}“ startet ({:?}, Platte {})", pair.name, cmd, drive.root);
            let name = pair.name.clone();
            let mut last = Instant::now() - Duration::from_secs(5);
            let status2 = status.clone();
            let link = crate::drive_link::query(&drive.root);
            match &link {
                Some(l) => log::info!("Backup-Platte {}: {} · {}", drive.root, l.product, l.text()),
                None => log::info!("Backup-Platte {}: Anbindung nicht ermittelbar", drive.root),
            }
            if let Some(p) = link.as_ref().and_then(|l| l.problem()) {
                log::warn!("Backup-Platte {}: {p}", drive.root);
                if link_warned.insert(format!("{}|{p}", pair.id)) {
                    notify(&tr!("Backup {name}: Platte langsam angeschlossen", name = &pair.name), &p);
                }
            } else {
                link_warned.retain(|k| !k.starts_with(&format!("{}|", pair.id)));
            }
            let meter = backup::Meter::default();
            if let Ok(mut m) = meter.link.lock() {
                *m = link.clone();
            }
            let mut live = backup::Live {
                running: true,
                pair: pair.id.clone(),
                name: pair.name.clone(),
                drive: drive.root.clone(),
                started: chrono::Utc::now().timestamp(),
                text: tr!("startet …").into(),
                link: link.as_ref().map(|l| l.text()).unwrap_or_default(),
                speed_warning: meter.warning().unwrap_or_default(),
                ..Default::default()
            };
            backup::write_live(&live);
            let mut progress = |p: &str| {
                if last.elapsed() >= Duration::from_millis(700) {
                    last = Instant::now();
                    let _ = status2.send(Status::Backup(format!("Backup {name}: {p}")));
                    live.text = p.to_string();
                    live.paused = SYNC_ACTIVE.load(Ordering::SeqCst);
                    live.updated = chrono::Utc::now().timestamp();
                    live.write_mb_s = meter.write_mb_s().unwrap_or(0.0);
                    live.verify_mb_s = meter.verify_mb_s().unwrap_or(0.0);
                    live.speed_warning = meter.warning().unwrap_or_default();
                    backup::write_live(&live);
                    if std::fs::remove_file(backup::cancel_request_path()).is_ok() {
                        log::info!("Backup-Abbruch aus dem Backup-Fenster");
                        BACKUP_CANCEL.store(true, Ordering::SeqCst);
                    }
                }
            };
            let mut ctl = backup::Control { cancel: &BACKUP_CANCEL, pause: &SYNC_ACTIVE, progress: &mut progress, meter: &meter, hidden: None, library: Some(fotocore::paths::library_path()) };
            let _ = status.send(Status::Backup(tr!("Backup {name}: startet …", name = &pair.name)));
            let result = backup::run(pair, &drive.root, &idx, &mut ctl);
            backup::write_live(&backup::Live {
                running: false,
                pair: pair.id.clone(),
                name: pair.name.clone(),
                drive: drive.root.clone(),
                updated: chrono::Utc::now().timestamp(),
                text: match &result {
                    Ok(st) => st.summary(),
                    Err(e) => format!("{e:#}"),
                },
                ok: result.as_ref().map(|st| st.ok()).unwrap_or(false),
                link: link.as_ref().map(|l| l.text()).unwrap_or_default(),
                write_mb_s: meter.write_mb_s().unwrap_or(0.0),
                verify_mb_s: meter.verify_mb_s().unwrap_or(0.0),
                speed_warning: meter.warning().unwrap_or_default(),
                ..Default::default()
            });
            // Zu langsam, obwohl die Verbindung passt (Messung) – einmal melden
            if let Some(w) = result.as_ref().ok().and_then(|st| st.speed_warning.clone())
                && link_warned.insert(format!("{}|{w}", pair.id))
            {
                notify(&tr!("Backup {name}: Platte langsam", name = &pair.name), &w);
            }
            match result {
                Ok(st) => {
                    if let Some(b) = &st.removal_blocked {
                        notify(&tr!("Backup {name}: nichts entfernt", name = &pair.name), b);
                    }
                    if let Some(r) = st.interrupted.as_ref().filter(|_| st.drive_lost()) {
                        let p = backup::pending_text(st.pending_files as u64, st.pending_bytes);
                        let pending = if p.is_empty() { String::new() } else { format!(" {p}.") };
                        notify(
                            &tr!("Backup {name} NICHT fertig", name = &pair.name),
                            &tr!("{r}.{pending} Es geht automatisch weiter, sobald die Platte wieder angeschlossen ist.", r, pending),
                        );
                    } else if st.noteworthy() || cmd == Some(BackupCmd::Now) {
                        let title = if st.cancelled {
                            tr!("Backup {name} abgebrochen", name = &pair.name)
                        } else if st.errors.is_empty() {
                            tr!("Backup {name} fertig", name = &pair.name)
                        } else {
                            tr!("Backup {name}: Probleme", name = &pair.name)
                        };
                        let mut text = st.summary();
                        if let Some(e) = st.errors.first() {
                            text.push_str(&format!("\n{e}"));
                        }
                        notify(&title, &text);
                    }
                }
                Err(e) => {
                    log::error!("Backup {}: {e:#}", pair.name);
                    notify(&format!("Backup {}", pair.name), &format!("{e:#}"));
                }
            }
            label = backup_label(&idx.run_info(&pair.id));
        }
        if cfg.backups.is_empty() {
            label = tr!("Backup: nicht eingerichtet").into();
        } else if label.is_empty() {
            label = match cfg.backups.iter().find(|p| p.drive_id.is_empty() && !p.bind_drive_letter.is_empty()) {
                Some(p) => tr!("Backup: wartet auf Platte {drive}", drive = &p.bind_drive_letter),
                None => tr!("Backup: deaktiviert").into(),
            };
        }
        let _ = status.send(Status::BackupIdle(label));
    }
}

pub fn run() -> Result<()> {
    // Erster Start: noch keine Konfiguration (vor `Config::load`, das sie anlegt)
    let first_start = !crate::config::config_path().exists() && !fotocore::intro::done();
    let cfg = Config::load()?;
    let testmode = fotocore::testmode::active();
    // Testmodus: nie den Autostart des echten Programms umstellen
    if !testmode && let Err(e) = system::set_autostart(cfg.autostart) {
        log::warn!("Autostart: {e:#}");
    }

    let paused = Arc::new(AtomicBool::new(false));
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (status_tx, status_rx) = mpsc::channel::<Status>();

    // Kartenerkennung: Laufwerke alle 1,5 s abfragen
    {
        let job_tx = job_tx.clone();
        let paused = paused.clone();
        std::thread::spawn(move || {
            let mut known: HashSet<String> = HashSet::new();
            let mut reappeared = card::Reappeared::default();
            loop {
                let current: HashSet<String> = card::camera_drives().into_iter().collect();
                CARD_PRESENT.store(!current.is_empty(), Ordering::SeqCst);
                for root in known.difference(&current) {
                    reappeared.gone(root, Instant::now());
                }
                for root in current.difference(&known) {
                    let synced = LAST_SYNCED.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if reappeared.is_same(root, card::volume_serial(root), synced.as_ref(), Instant::now()) {
                        log::info!("Karte {root} ist nach dem Auswerfen wieder da – kein neuer Sync");
                        continue;
                    }
                    log::info!("Karte erkannt: {root}");
                    // Testmodus: echte Karten nur, wenn das im Testmodus erlaubt wurde
                    if !fotocore::testmode::cards_allowed() {
                        log::info!("Testmodus: Karte {root} wird nicht verarbeitet (nicht erlaubt)");
                        continue;
                    }
                    if !paused.load(Ordering::SeqCst) {
                        let _ = job_tx.send(Job { root: root.clone(), manual: false });
                    }
                }
                known = current;
                std::thread::sleep(Duration::from_millis(1500));
            }
        });
    }

    // Vorschauen für die Library im Hintergrund erzeugen (auch Reste vom letzten Lauf)
    let (preview_tx, preview_rx) = mpsc::channel::<()>();
    let _ = PREVIEW_TX.set(preview_tx.clone());
    std::thread::spawn(move || preview_worker(preview_rx));
    let _ = preview_tx.send(());

    // Prüfsummen für die Duplikatsuche in fotoLib vorberechnen (Hintergrund-Priorität,
    // ruht während Sync und Backup)
    fotocore::os::spawn_dup_hashing(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running));
    // Ereignis-Stichwörter für den Bestand nachtragen (Sperre bleibt bei fotoSync, solange es läuft)
    fotocore::event_keywords::spawn_background(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running), true);
    // Benannte Fuji-Looks als Stichwort, falls in fotoLib eingeschaltet
    fotocore::look_keywords::spawn_background(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running), true);
    // Bildqualität und Serien für fotoLib messen (hält die Sperre, solange fotoSync läuft)
    fotocore::quality::spawn_background(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running), true);
    // Aufnahmedaten (Blende, Zeit, ISO …) für Filter im Bestand nachtragen
    fotocore::exif_values::spawn_background(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running), true);

    // Protokolle auf die eingestellte Zahl Tage kürzen: jetzt und danach einmal am Tag
    std::thread::spawn(|| {
        loop {
            let days = Config::load().map(|c| c.log_keep_days).unwrap_or(30);
            match fotocore::log_files::prune(&crate::config::log_dir(), days) {
                Ok(n) if n > 0 => log::info!("Protokolle gekürzt: {n} Zeilen älter als {days} Tage entfernt"),
                Ok(_) => {}
                Err(e) => log::warn!("Protokolle kürzen: {e:#}"),
            }
            std::thread::sleep(Duration::from_secs(24 * 3600));
        }
    });

    // Frühere Importe in den Sync-Verlauf übernehmen
    std::thread::spawn(|| {
        if let (Ok(h), Ok(lib)) = (crate::history::History::open_default(), fotocore::library::Library::open_default()) {
            match h.backfill_from_library(&lib.conn) {
                Ok(n) if n > 0 => log::info!("{n} frühere Importe in den Sync-Verlauf übernommen"),
                Ok(_) => {}
                Err(e) => log::warn!("Sync-Verlauf übernehmen: {e:#}"),
            }
            // eingestellte Länge des Verlaufs einhalten (auch nach einer Änderung der Einstellung)
            let keep = Config::load().map(|c| c.history_keep_syncs).unwrap_or(500);
            if let Err(e) = h.prune(keep) {
                log::warn!("Sync-Verlauf kürzen: {e:#}");
            }
        }
    });

    // Backup im Hintergrund
    let (backup_tx, backup_rx) = mpsc::channel::<BackupCmd>();
    let _ = BACKUP_TX.set(backup_tx.clone());
    {
        let status_tx = status_tx.clone();
        std::thread::spawn(move || backup_scheduler(backup_rx, status_tx));
    }
    if first_start {
        // Einführung mit Sync, Backup und Library-Ordner (bietet auch das Backup an)
        let _ = Config::update(|c| c.backup_setup_offered = true);
        open_intro();
    } else if cfg.backups.is_empty() && !cfg.backup_setup_offered {
        // Backup-Einrichtung einmalig anbieten
        let _ = Config::update(|c| c.backup_setup_offered = true);
        open_settings_tab("backup-settings");
    }

    // MCP-Server (Status, Verlauf, Backup, Library) für KI-Assistenten auf 127.0.0.1
    {
        let job_tx = job_tx.clone();
        crate::mcp::start(paused.clone(), move || {
            let drives = card::camera_drives();
            for root in &drives {
                let _ = job_tx.send(Job { root: root.clone(), manual: true });
            }
            drives
        });
    }

    // Programm-Updates (nie während Sync oder Backup; im Testmodus nie – sonst tauschte der
    // Testlauf die echten Programmdateien)
    if !testmode {
        crate::updater::start(|| SYNC_ACTIVE.load(Ordering::SeqCst) || crate::backup::read_live().is_some_and(|l| l.running));
    }

    // Abarbeitung: immer nur ein Sync gleichzeitig
    std::thread::spawn(move || worker(job_rx, status_tx));

    // Tray-Icon (benötigt Nachrichtenschleife im Hauptthread)
    // Beschriftet werden die Einträge von `label_tray` (beim Start und nach einer Sprachumstellung)
    let status_item = MenuItem::new("", false, None);
    let settings_item = MenuItem::new("", true, None);
    let sync_item = MenuItem::new("", false, None);
    let rating_item = MenuItem::new("", true, None);
    let backup_status_item = MenuItem::new("Backup: …", false, None);
    let backup_now_item = MenuItem::new("", true, None);
    let backup_window_item = MenuItem::new("", true, None);
    let history_item = MenuItem::new("", true, None);
    let backup_settings_item = MenuItem::new("", true, None);
    let backup_cancel_item = MenuItem::new("", false, None);
    let pause_item = CheckMenuItem::new("", true, false, None);
    let log_item = MenuItem::new("", true, None);
    let update_item = MenuItem::new("", true, None);
    let help_item = MenuItem::new("", true, None);
    let intro_item = MenuItem::new("", true, None);
    let quit_item = MenuItem::new("", true, None);
    let fixed_items: [(&MenuItem, &str); 13] = [
        (&settings_item, tk!("Einstellungen…")),
        (&sync_item, tk!("Eingesteckte Karte jetzt synchronisieren")),
        (&rating_item, tk!("Fotos bewerten (fotoLib)…")),
        (&backup_now_item, tk!("Backup jetzt ausführen")),
        (&backup_window_item, tk!("Backup-Status…")),
        (&history_item, tk!("Verlauf…")),
        (&backup_settings_item, tk!("Backup-Einstellungen…")),
        (&backup_cancel_item, tk!("Laufendes Backup abbrechen")),
        (&log_item, tk!("Log-Ordner öffnen")),
        (&update_item, tk!("Nach Updates suchen")),
        (&help_item, tk!("Hilfe …")),
        (&intro_item, tk!("Einführung …")),
        (&quit_item, tk!("Beenden")),
    ];
    let label_tray = || {
        for (item, key) in &fixed_items {
            item.set_text(fotocore::i18n::t(key));
        }
        pause_item.set_text(tr!("Automatischen Sync pausieren"));
    };
    label_tray();
    status_item.set_text(idle_text(&cfg.last_sync));
    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &backup_status_item,
        &PredefinedMenuItem::separator(),
        &settings_item,
        &sync_item,
        &history_item,
        &rating_item,
        &PredefinedMenuItem::separator(),
        &backup_window_item,
        &backup_now_item,
        &backup_cancel_item,
        &backup_settings_item,
        &PredefinedMenuItem::separator(),
        &pause_item,
        &log_item,
        &update_item,
        &help_item,
        &intro_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])?;
    let idle_icon = Icon::from_rgba(crate::icon::rgba(None), crate::icon::SIZE, crate::icon::SIZE)?;
    let busy_icon = Icon::from_rgba(crate::icon::rgba(Some([240, 150, 30])), crate::icon::SIZE, crate::icon::SIZE)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(fotocore::testmode::title(&format!("fotoSync – {}", tr!("bereit"))))
        .with_icon(idle_icon.clone())
        .build()?;

    let mut backup_running = false;
    // Läuft gerade ein Sync? (sonst darf eine Sprachumstellung die Statuszeile neu setzen)
    let mut sync_busy = false;
    let mut update_refresh = Instant::now() - Duration::from_secs(60);
    let mut update_available = false;
    let set_status = |t: &str| {
        if let Ok(mut s) = crate::mcp::STATUS.lock() {
            *s = t.to_string();
        }
    };
    set_status(&idle_text(&cfg.last_sync));
    loop {
        pump_messages(Duration::from_millis(100));
        // Sprache in einem anderen Programm oder im Einstellungsfenster umgestellt: Menü neu beschriften
        if fotocore::i18n::poll() {
            label_tray();
            update_refresh = Instant::now() - Duration::from_secs(60);
            if !sync_busy {
                let text = idle_text(&Config::load().map(|c| c.last_sync).unwrap_or_default());
                set_status(&text);
                status_item.set_text(&text);
                let _ = tray.set_tooltip(Some(fotocore::testmode::title(&format!("fotoSync – {text}"))));
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == settings_item.id() {
                open_settings();
            } else if ev.id == sync_item.id() {
                let allowed = fotocore::testmode::cards_allowed();
                let drives = if allowed { card::camera_drives() } else { Vec::new() };
                if !allowed {
                    notify(tr!("Testmodus"), tr!("SD-Karten sind im Testmodus gesperrt. Erlauben unter Einstellungen → Allgemein → Testmodus."));
                } else if drives.is_empty() {
                    notify(tr!("Keine Karte"), tr!("Es ist keine SD-Karte mit DCIM-Ordner eingesteckt."));
                }
                for root in drives {
                    let _ = job_tx.send(Job { root, manual: true });
                }
            } else if ev.id == backup_now_item.id() {
                if let Some(tx) = BACKUP_TX.get() {
                    let _ = tx.send(BackupCmd::Now);
                }
            } else if ev.id == history_item.id() {
                open_settings_tab("history");
            } else if ev.id == backup_window_item.id() {
                open_settings_tab("backup");
            } else if ev.id == backup_settings_item.id() {
                open_settings_tab("backup-settings");
            } else if ev.id == backup_cancel_item.id() {
                BACKUP_CANCEL.store(true, Ordering::SeqCst);
            } else if ev.id == rating_item.id() {
                open_rating();
            } else if ev.id == pause_item.id() {
                paused.store(pause_item.is_checked(), Ordering::SeqCst);
            } else if ev.id == log_item.id() {
                system::open_path(&crate::config::log_dir());
            } else if ev.id == update_item.id() {
                // Verfügbares Update installieren, sonst suchen (Ergebnis in Einstellungen → Allgemein)
                let req = if update_available { fotocore::update::Request::Install } else { fotocore::update::Request::Check };
                if let Err(e) = fotocore::update::request(req) {
                    log::warn!("Update anfordern: {e}");
                }
                if !update_available {
                    open_settings_tab("general");
                }
                update_refresh = Instant::now() - Duration::from_secs(60);
            } else if ev.id == help_item.id() {
                open_help("manual");
            } else if ev.id == intro_item.id() {
                open_intro();
            } else if ev.id == quit_item.id() {
                log::info!("Beendet über Tray-Menü");
                drop(tray);
                std::process::exit(0);
            }
        }
        // Pause kann auch über MCP umgeschaltet werden (nach den Menü-Ereignissen prüfen,
        // sonst würde ein Klick im Menü gleich wieder zurückgesetzt)
        if pause_item.is_checked() != paused.load(Ordering::SeqCst) {
            pause_item.set_checked(paused.load(Ordering::SeqCst));
        }
        if update_refresh.elapsed() > Duration::from_secs(3) {
            update_refresh = Instant::now();
            // fotoLib bittet ums Beenden (Umzug der Datenbank) – nie mitten in Sync oder Backup
            if fotocore::relocate::fotosync_quit_requested() && !SYNC_ACTIVE.load(Ordering::SeqCst) && !crate::backup::read_live().is_some_and(|l| l.running) {
                fotocore::relocate::clear_fotosync_quit_request();
                log::info!("Beendet auf Anforderung von fotoLib (Umzug der Datenbank)");
                drop(tray);
                std::process::exit(0);
            }
            let st = fotocore::update::Status::load();
            update_available = st.newer_available().is_some();
            let text = crate::updater::menu_text(&st).unwrap_or_else(|| tr!("Nach Updates suchen").into());
            if update_item.text() != text {
                update_item.set_text(&text);
            }
            update_item.set_enabled(st.activity.is_empty());
            // ohne eingesteckte Karte gibt es nichts zu synchronisieren
            let can_sync = CARD_PRESENT.load(Ordering::SeqCst) && !sync_busy;
            if sync_item.is_enabled() != can_sync {
                sync_item.set_enabled(can_sync);
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                open_settings();
            }
        }
        while let Ok(st) = status_rx.try_recv() {
            match st {
                Status::Backup(text) => {
                    backup_status_item.set_text(&text);
                    backup_cancel_item.set_enabled(true);
                    backup_running = true;
                    let _ = tray.set_tooltip(Some(fotocore::testmode::title(&format!("fotoSync – {text}"))));
                    let _ = tray.set_icon(Some(busy_icon.clone()));
                }
                Status::BackupIdle(text) => {
                    backup_status_item.set_text(&text);
                    backup_cancel_item.set_enabled(false);
                    if backup_running {
                        backup_running = false;
                        let _ = tray.set_tooltip(Some(fotocore::testmode::title(&format!("fotoSync – {text}"))));
                        let _ = tray.set_icon(Some(idle_icon.clone()));
                    }
                }
                Status::Idle(text) => {
                    sync_busy = false;
                    set_status(&text);
                    status_item.set_text(&text);
                    let _ = tray.set_tooltip(Some(fotocore::testmode::title(&format!("fotoSync – {text}"))));
                    let _ = tray.set_icon(Some(idle_icon.clone()));
                }
                Status::Busy(text) => {
                    sync_busy = true;
                    set_status(&text);
                    status_item.set_text(&text);
                    let _ = tray.set_tooltip(Some(fotocore::testmode::title(&format!("fotoSync – {text}"))));
                    let _ = tray.set_icon(Some(busy_icon.clone()));
                }
            }
        }
    }
}

/// Statuszeile im Ruhezustand: „Bereit“ oder der letzte Sync.
fn idle_text(last_sync: &str) -> String {
    if last_sync.trim().is_empty() { tr!("Bereit – warte auf SD-Karte").into() } else { tr!("Letzter Sync: {last}", last = last_sync) }
}

/// macOS/Linux: noch keine eigene Ereignisschleife für das Tray-Symbol
/// (Linux bräuchte GTK, macOS den Haupt-Thread von AppKit).
#[cfg(not(windows))]
fn pump_messages(timeout: Duration) {
    std::thread::sleep(timeout);
}

#[cfg(windows)]
fn pump_messages(timeout: Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
    };
    unsafe {
        MsgWaitForMultipleObjects(0, std::ptr::null(), 0, timeout.as_millis() as u32, QS_ALLINPUT);
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Hilfefenster (Handbuch, Versionen) als eigenes Programmfenster öffnen; `tab`: manual, versions.
pub fn open_help(tab: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--ui", "help", "--tab", tab]).spawn();
    }
}


/// Startet fotoLib (liegt neben fotosync.exe) mit dem neuesten Import.
pub fn open_rating() {
    let Some(exe) = fotocore::os::sibling_exe("fotolib") else { return };
    if !exe.is_file() {
        notify(tr!("fotoLib nicht gefunden"), &tr!("{path} fehlt.", path = exe.display()));
        return;
    }
    let mut cmd = std::process::Command::new(&exe);
    let newest: Option<i64> = fotocore::library::Library::open_default()
        .ok()
        .and_then(|lib| lib.conn.query_row("SELECT MAX(id) FROM imports", [], |r| r.get(0)).ok().flatten());
    if let Some(id) = newest {
        cmd.args(["--import", &id.to_string()]);
    }
    if let Err(e) = cmd.spawn() {
        log::error!("fotoLib starten: {e}");
    }
}

/// Öffnet das Einstellungsfenster auf einem Reiter (siehe `settings_ui::parse_tab`).
pub fn open_settings_tab(tab: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--ui", "settings", "--tab", tab]).spawn();
    }
}

/// Öffnet die Einführung (erster Start, Tray-Menü „Einführung …“).
pub fn open_intro() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--ui", "intro"]).spawn();
    }
}

pub fn open_settings() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--ui", "settings"]).spawn();
    }
}

struct SyncHistoryInput<'a> {
    started: i64,
    import_id: Option<i64>,
    card_id: String,
    card_name: String,
    drive: String,
    event: String,
    plan: &'a [sync::PlanItem],
    results: &'a [sync::ItemResult],
    deleted: &'a HashSet<std::path::PathBuf>,
    delete_failed: &'a [String],
    failed: &'a [String],
    cancelled: bool,
    ok: bool,
}

/// Speichert den Sync im Verlauf (Fehler hier beeinträchtigen den Sync nicht).
fn record_history(i: SyncHistoryInput) {
    use crate::history::{History, SyncFile, SyncRun};
    let dest_of: std::collections::HashMap<&std::path::Path, &std::path::Path> =
        i.plan.iter().map(|p| (p.src.as_path(), p.dest.as_path())).collect();
    let mut folders: Vec<String> = Vec::new();
    let mut files = Vec::with_capacity(i.results.len());
    let (mut copied, mut copied_bytes, mut present) = (0u64, 0u64, 0u64);
    for r in i.results {
        let (outcome, dest) = match &r.outcome {
            Outcome::Copied { dest, .. } => {
                copied += 1;
                copied_bytes += r.size;
                ("copied", dest.as_path())
            }
            Outcome::AlreadyPresent { dest, .. } => {
                present += 1;
                ("present", dest.as_path())
            }
            Outcome::Failed(_) => ("failed", dest_of.get(r.src.as_path()).copied().unwrap_or(std::path::Path::new(""))),
        };
        if let Some(parent) = dest.parent().map(|p| p.display().to_string())
            && !parent.is_empty()
            && !folders.contains(&parent)
        {
            folders.push(parent);
        }
        files.push(SyncFile {
            src: r.src.display().to_string(),
            dest: dest.display().to_string(),
            outcome: outcome.into(),
            size: r.size,
            deleted: i.deleted.contains(&r.src),
        });
    }
    let run = SyncRun {
        started: i.started,
        import_id: i.import_id,
        ended: chrono::Utc::now().timestamp(),
        card_id: i.card_id,
        card_name: i.card_name,
        drive: i.drive,
        event: i.event,
        files: i.results.len() as u64,
        copied,
        copied_bytes,
        present,
        failed: i.failed.len() as u64,
        deleted: i.deleted.len() as u64,
        delete_failed: i.delete_failed.len() as u64,
        cancelled: i.cancelled,
        ok: i.ok,
        folders: folders.join("
"),
        errors: i.failed.iter().chain(i.delete_failed.iter()).cloned().collect::<Vec<_>>().join("
"),
        ..Default::default()
    };
    let keep = Config::load().map(|c| c.history_keep_syncs).unwrap_or(500);
    if let Err(e) = History::open_default().and_then(|h| h.add(&run, &files).and_then(|_| h.prune(keep))) {
        log::warn!("Sync-Verlauf: {e:#}");
    }
}

static PREVIEW_TX: std::sync::OnceLock<Sender<()>> = std::sync::OnceLock::new();

/// Trägt die gesicherten Dateien in die Foto-Library ein und stößt die
/// Vorschau-Erzeugung an. Fehler hier beeinträchtigen den Sync nicht.
fn register_in_library(results: &[sync::ItemResult], card: &str, event: &str) -> Option<i64> {
    let mut import = None;
    let res = (|| -> Result<usize> {
        let lib = fotocore::library::Library::open_default()?;
        let import_id = lib.new_import(card, event)?;
        import = Some(import_id);
        // Metadaten vorab lesen (dauert bei vielen Dateien/Videos), dann in kurzen
        // Paketen schreiben – sonst ist die Library minutenlang für fotoLib gesperrt.
        let items: Vec<_> = results
            .iter()
            .filter_map(|r| {
                let (dest, _) = r.verified()?;
                let video = fotocore::library::Kind::from_ext(&dest.extension().unwrap_or_default().to_string_lossy()) == fotocore::library::Kind::Video;
                let orig = r.src.file_name().unwrap_or_default().to_string_lossy().to_string();
                Some((dest, meta::read(dest, video), orig))
            })
            .collect();
        let mut n = 0;
        for chunk in items.chunks(100) {
            lib.conn.execute_batch("BEGIN IMMEDIATE")?;
            for (dest, m, orig) in chunk {
                match lib.upsert_file(dest, m, orig, Some(import_id)) {
                    Ok(_) => n += 1,
                    Err(e) => log::warn!("Library {}: {e:#}", dest.display()),
                }
            }
            lib.conn.execute_batch("COMMIT")?;
        }
        // Ereignis aus dem Zielordner (`20261206_Weihnachtsmarkt`) gleich als Stichwort setzen
        let mut folders: Vec<std::path::PathBuf> = items.iter().filter_map(|(d, _, _)| d.parent().map(|p| p.to_path_buf())).collect();
        folders.sort();
        folders.dedup();
        fotocore::event_keywords::apply_folders_if_enabled(&lib, &folders);
        Ok(n)
    })();
    match res {
        Ok(n) => log::info!("{n} Dateien in die Library eingetragen"),
        Err(e) => log::error!("Library-Import: {e:#}"),
    }
    if let Some(tx) = PREVIEW_TX.get() {
        let _ = tx.send(());
    }
    import
}

/// So oft schaut der Vorschau-Worker auch ohne Anstoß nach fehlenden Vorschauen:
/// Ordner, die fotoRating hinzufügt, landen nur in der Library.
const PREVIEW_POLL: Duration = Duration::from_secs(30);

/// Erzeugt die Vorschauen der Library in zwei Stufen: zuerst alle Miniaturen (schnell,
/// mit vielen Threads), danach die Bildschirmvorschauen (2560 px) mit wenigen Threads
/// auf Hintergrund-Priorität, damit man davon nichts merkt. Neue Miniaturen gehen immer
/// vor; während eine Karte kopiert wird, ruhen die Bildschirmvorschauen. Was man in
/// fotoRating/fotoViewer anklickt, erzeugen die selbst sofort.
fn preview_worker(rx: Receiver<()>) {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let thumb_threads = cpus.clamp(1, 8);
    let screen_threads = (cpus / 4).clamp(1, 2);
    let mut wake = true;
    let mut opened: Option<fotocore::library::Library> = None;
    loop {
        if !wake {
            match rx.recv_timeout(PREVIEW_POLL) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        wake = false;
        while rx.try_recv().is_ok() {}
        if opened.is_none() {
            match fotocore::library::Library::open_default() {
                Ok(l) => opened = Some(l),
                Err(e) => {
                    log::error!("Library öffnen: {e:#}");
                    continue;
                }
            }
        }
        let Some(lib) = opened.as_ref() else { continue };
        // Stufe 1: Miniaturen
        let started = Instant::now();
        let mut total = 0;
        loop {
            let batch = match lib.pending_previews(thumb_threads * 4) {
                Ok(b) if !b.is_empty() => b,
                Ok(_) => break,
                Err(e) => {
                    log::error!("Vorschauen abfragen: {e:#}");
                    break;
                }
            };
            for (id, state) in run_previews(&batch, thumb_threads, false) {
                let _ = lib.set_preview_state(id, state);
                total += 1;
            }
        }
        if total > 0 {
            log::info!("{total} Miniaturen in {:.1} s erzeugt", started.elapsed().as_secs_f32());
        }
        // Stufe 2: Bildschirmvorschauen, in kleinen Paketen – danach wieder nachsehen,
        // ob neue Miniaturen anstehen (neuer Anstoß oder neue Dateien in der Library)
        let started = Instant::now();
        let mut total = 0;
        loop {
            if SYNC_ACTIVE.load(Ordering::SeqCst) {
                break;
            }
            if rx.try_recv().is_ok() || lib.pending_previews(1).is_ok_and(|b| !b.is_empty()) {
                wake = true;
                break;
            }
            let batch = match lib.pending_screens(screen_threads * 2) {
                Ok(b) if !b.is_empty() => b,
                Ok(_) => break,
                Err(e) => {
                    log::error!("Bildschirmvorschauen abfragen: {e:#}");
                    break;
                }
            };
            for (id, state) in run_previews(&batch, screen_threads, true) {
                let _ = lib.set_screen_state(id, state);
                total += 1;
            }
        }
        if total > 0 {
            log::info!("{total} Bildschirmvorschauen in {:.1} s nachgezogen", started.elapsed().as_secs_f32());
        }
    }
}

/// Erzeugt die Vorschauen eines Pakets parallel; liefert (id, Zustand) je Datei.
/// `screen`: Bildschirmvorschau auf Threads mit Hintergrund-Priorität (CPU und Platte),
/// sonst nur die Miniatur.
fn run_previews(batch: &[(i64, std::path::PathBuf)], threads: usize, screen: bool) -> Vec<(i64, &'static str)> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                if screen {
                    background_priority();
                }
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some((id, path)) = batch.get(i) else { break };
                    let res = if screen { fotocore::preview::generate_screen(path) } else { fotocore::preview::generate_thumb(path) };
                    let state = match res {
                        Ok(fotocore::preview::Outcome::Created) => "ok",
                        Ok(fotocore::preview::Outcome::Unsupported) => "unsupported",
                        Err(e) => {
                            log::warn!("Vorschau {}: {e:#}", path.display());
                            "failed"
                        }
                    };
                    results.lock().unwrap().push((*id, state));
                }
            });
        }
    });
    results.into_inner().unwrap()
}

/// Senkt CPU-, E/A- und Speicher-Priorität des aktuellen Threads (er endet mit dem Paket).
fn background_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Zuletzt ohne Abbruch synchronisierte Karte (Laufwerk, Seriennummer), siehe [`card::Reappeared`].
static LAST_SYNCED: std::sync::Mutex<Option<(String, u32)>> = std::sync::Mutex::new(None);

fn worker(rx: Receiver<Job>, status: Sender<Status>) {
    for job in rx {
        // Während ein Update die Programmdateien tauscht, beginnt kein Sync (der Dienst
        // startet gleich neu und erkennt die Karte dann wieder)
        while crate::updater::UPDATING.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(500));
        }
        if !std::path::Path::new(&job.root).join("DCIM").is_dir() {
            continue; // Karte inzwischen entfernt
        }
        let _ = status.send(Status::Busy(tr!("Synchronisiere {drive}", drive = &job.root)));
        SYNC_ACTIVE.store(true, Ordering::SeqCst);
        let result = handle_card(&job.root, job.manual, &status);
        SYNC_ACTIVE.store(false, Ordering::SeqCst);
        if matches!(result, Ok(Some(_))) {
            if let Some(tx) = BACKUP_TX.get() {
                let _ = tx.send(BackupCmd::AfterSync);
            }
        }
        let text = match result {
            Ok(Some(summary)) => summary,
            Ok(None) => idle_text(&Config::load().map(|c| c.last_sync).unwrap_or_default()),
            Err(e) => {
                log::error!("Sync {}: {e:#}", job.root);
                notify(tr!("Fehler"), &format!("{e:#}"));
                tr!("Fehler: {e}", e)
            }
        };
        let text = if text.trim().is_empty() { idle_text("") } else { text };
        let _ = status.send(Status::Idle(text));
    }
}

/// Behandelt eine eingesteckte Karte vollständig. Gibt den Statustext zurück.
fn handle_card(root: &str, manual: bool, status: &Sender<Status>) -> Result<Option<String>> {
    let cfg = Config::load()?;
    let files = card::scan(root, &cfg);
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    let first_photo = files.iter().find(|f| !f.is_video).map(|f| meta::read(&f.path, false));
    let serial = first_photo.as_ref().map(|m| m.serial.clone()).unwrap_or_default();
    let model = first_photo.as_ref().map(|m| m.model.clone()).unwrap_or_default();

    // Karte identifizieren
    let marker = card::read_marker(root);
    let mut known: Option<Card> = marker.as_deref().and_then(|id| cfg.card(id).cloned());
    if known.is_none() && marker.is_none() && !serial.is_empty() {
        // Nach dem Formatieren fehlt die ID-Datei: über die Kamera-Seriennummer wiedererkennen
        if let Some(c) = cfg.cards.iter().find(|c| c.camera_serials.contains(&serial)) {
            log::info!("Karte {root} über Kamera-Seriennummer als „{}“ erkannt", c.name);
            if let Err(e) = card::write_marker(root, &c.id) {
                log::warn!("ID-Datei schreiben: {e:#}");
            }
            known = Some(c.clone());
        }
    }

    if let Some(c) = &known {
        if c.mode == CardMode::Ignore && !manual {
            log::info!("Karte „{}“ wird ignoriert", c.name);
            return Ok(None);
        }
    }
    if files.is_empty() {
        if let Some(c) = &known {
            notify(&c.name, tr!("Keine Fotos oder Videos auf der Karte."));
        } else if manual {
            notify(tr!("Leere Karte"), tr!("Keine Fotos oder Videos auf der Karte."));
        }
        return Ok(None);
    }

    let mut ui = match UiSession::spawn() {
        Ok(ui) => Some(ui),
        Err(e) => {
            log::error!("Popup starten: {e}");
            None
        }
    };
    let send = |ui: &mut Option<UiSession>, msg: ToUi| {
        if let Some(u) = ui {
            u.send(&msg);
        }
    };
    let recv = |ui: &Option<UiSession>| -> Recv {
        match ui {
            Some(u) => u.recv(None),
            None => Recv::Closed,
        }
    };

    // Unbekannte Karte: nachfragen
    let mut card_name;
    let delete_policy;
    let mut auto_eject;
    let card_id: Option<String>;
    match &known {
        Some(c) => {
            card_name = c.name.clone();
            delete_policy = c.delete_policy;
            auto_eject = c.auto_eject;
            card_id = Some(c.id.clone());
        }
        None => {
            let suggested = if model.is_empty() { tr!("SD-Karte").to_string() } else { model.clone() };
            let sample_file = files.iter().find(|f| !f.is_video).or(files.first()).map(|f| f.path.to_string_lossy().to_string()).unwrap_or_default();
            send(&mut ui, ToUi::AskCard { drive: root.to_string(), files: files.len(), bytes: total_bytes, suggested_name: suggested, sample_file });
            let (choice, name, policy, eject) = match recv(&ui) {
                Recv::Msg(FromUi::Card { choice, name, delete_policy, auto_eject }) => (choice, name, delete_policy, auto_eject),
                _ => (CardChoice::Skip, String::new(), DeletePolicy::Ask, false),
            };
            auto_eject = eject;
            card_name = if name.trim().is_empty() { tr!("SD-Karte").into() } else { name.trim().to_string() };
            delete_policy = policy;
            match choice {
                CardChoice::Skip => return Ok(None),
                CardChoice::Once => card_id = None,
                CardChoice::Always | CardChoice::Never => {
                    let id = marker.clone().unwrap_or_else(|| card::new_card_id(root));
                    if let Err(e) = card::write_marker(root, &id) {
                        log::warn!("ID-Datei schreiben: {e:#}");
                        notify(
                            tr!("Karte nicht gespeichert"),
                            tr!("Auf die Karte kann nicht geschrieben werden (Schreibschutz?). Sie wird beim nächsten Mal erneut abgefragt."),
                        );
                    }
                    let mode = if choice == CardChoice::Never { CardMode::Ignore } else { CardMode::Sync };
                    let new_card = Card {
                        id: id.clone(),
                        name: card_name.clone(),
                        mode,
                        delete_policy,
                        auto_eject,
                        camera_serials: if serial.is_empty() { vec![] } else { vec![serial.clone()] },
                    };
                    Config::update(|c| {
                        c.cards.retain(|x| x.id != id);
                        c.cards.push(new_card);
                    })?;
                    if choice == CardChoice::Never {
                        return Ok(None);
                    }
                    card_id = Some(id);
                }
            }
        }
    }
    if card_name.is_empty() {
        card_name = tr!("SD-Karte").into();
    }

    // Ereignisname
    send(
        &mut ui,
        ToUi::AskEvent {
            card: card_name.clone(),
            files: files.len(),
            bytes: total_bytes,
            suggestions: visible_event_history(&cfg),
            timeout_secs: cfg.event_timeout_secs,
        },
    );
    let event = loop {
        match recv(&ui) {
            Recv::Msg(FromUi::Event { event }) => break event.unwrap_or_default().trim().to_string(),
            Recv::Msg(FromUi::ForgetEvent { event }) => {
                // × am Vorschlag: aus der Liste streichen, weiter auf die Antwort warten
                if let Err(e) = Config::update(|c| c.forget_event(&event)) {
                    log::warn!("Ereignis-Vorschlag entfernen: {e:#}");
                } else {
                    log::info!("Ereignis-Vorschlag entfernt: {event}");
                }
            }
            Recv::Msg(FromUi::Cancel) => {
                notify(&card_name, tr!("Sync abgebrochen."));
                return Ok(None);
            }
            _ => break String::new(),
        }
    };
    let ui_closed_early = !ui.as_mut().map(|u| u.is_open()).unwrap_or(false);
    if ui_closed_early {
        notify(&card_name, &trn!(files.len(), "Synchronisiere {n} Datei ({size}) …", "Synchronisiere {n} Dateien ({size}) …", size = format_bytes(total_bytes)));
    }

    // Planen und kopieren
    let started = chrono::Utc::now().timestamp();
    let cfg = Config::load()?;
    let plan = sync::plan(&files, &cfg, &event, &card_name)?;
    let cancel = AtomicBool::new(false);
    let mut last_send = Instant::now() - Duration::from_secs(1);
    let mut last_status = Instant::now();
    let results = sync::execute(&plan, &cancel, |p| {
        if let Some(u) = &mut ui {
            while let Some(m) = u.try_recv() {
                if matches!(m, FromUi::Cancel) {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            if last_send.elapsed() >= Duration::from_millis(150) || p.bytes_done == p.bytes_total {
                last_send = Instant::now();
                u.send(&ToUi::Progress {
                    // Schlüssel, das Popup übersetzt ihn erst beim Anzeigen (und vergleicht ihn)
                    phase: tk!("Kopiere").into(),
                    index: p.file_index,
                    count: p.file_count,
                    bytes_done: p.bytes_done,
                    bytes_total: p.bytes_total,
                    current: p.current.to_string(),
                    dest: p.dest.to_string(),
                });
            }
        }
        if last_status.elapsed() >= Duration::from_secs(2) {
            last_status = Instant::now();
            let _ = status.send(Status::Busy(tr!(
                "Sync {card}: {i} von {n} Dateien",
                card = &card_name,
                i = p.file_index.min(p.file_count),
                n = p.file_count
            )));
        }
    });
    let cancelled = cancel.load(Ordering::SeqCst);

    let copied = results.iter().filter(|r| matches!(r.outcome, Outcome::Copied { .. })).count();
    let present = results.iter().filter(|r| matches!(r.outcome, Outcome::AlreadyPresent { .. })).count();
    let failed: Vec<_> = results
        .iter()
        .filter_map(|r| match &r.outcome {
            Outcome::Failed(e) => Some(format!("{}: {e}", r.src.file_name().unwrap_or_default().to_string_lossy())),
            _ => None,
        })
        .collect();
    let verified: Vec<_> = results.iter().filter(|r| r.verified().is_some()).collect();
    let import_id = register_in_library(&results, &card_name, &event);

    // Löschen
    let mut deleted = 0usize;
    let mut deleted_srcs: HashSet<std::path::PathBuf> = HashSet::new();
    let mut delete_failed: Vec<String> = Vec::new();
    let mut remember_policy: Option<DeletePolicy> = None;
    if !cancelled && !verified.is_empty() {
        let do_delete = match delete_policy {
            DeletePolicy::Always => true,
            DeletePolicy::Never => false,
            DeletePolicy::Ask => {
                if ui.as_mut().map(|u| u.is_open()).unwrap_or(false) {
                    send(
                        &mut ui,
                        ToUi::AskDelete {
                            count: verified.len(),
                            bytes: verified.iter().map(|r| r.size).sum(),
                            failed: failed.len(),
                            can_remember: card_id.is_some(),
                        },
                    );
                    match recv(&ui) {
                        Recv::Msg(FromUi::Delete { delete, remember }) => {
                            if remember {
                                remember_policy = Some(if delete { DeletePolicy::Always } else { DeletePolicy::Never });
                            }
                            delete
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            }
        };
        if do_delete {
            let total: u64 = verified.iter().map(|r| r.size).sum();
            let mut done = 0u64;
            for (i, r) in verified.iter().enumerate() {
                let name = r.src.file_name().unwrap_or_default().to_string_lossy().to_string();
                send(
                    &mut ui,
                    ToUi::Progress {
                        phase: tk!("Prüfe und lösche").into(),
                        index: i,
                        count: verified.len(),
                        bytes_done: done,
                        bytes_total: total,
                        current: name.clone(),
                        dest: r.verified().map(|(d, _)| d.to_string_lossy().to_string()).unwrap_or_default(),
                    },
                );
                match sync::delete_verified(r) {
                    Ok(()) => {
                        deleted += 1;
                        deleted_srcs.insert(r.src.clone());
                    }
                    Err(e) => {
                        log::warn!("Nicht gelöscht {}: {e:#}", r.src.display());
                        delete_failed.push(format!("{name}: {e}"));
                    }
                }
                done += r.size;
            }
        }
    }

    // Zusammenfassung
    let mut lines = vec![trn!(copied, "{n} Datei kopiert und verifiziert", "{n} Dateien kopiert und verifiziert")];
    if present > 0 {
        lines.push(trn!(present, "{n} Datei war bereits vorhanden", "{n} Dateien waren bereits vorhanden"));
    }
    if deleted > 0 {
        lines.push(trn!(deleted, "{n} Datei von der Karte gelöscht", "{n} Dateien von der Karte gelöscht"));
    }
    if !event.is_empty() {
        lines.push(tr!("Ereignis: {event}", event = &event));
    }
    if cancelled {
        lines.push(tr!("Sync wurde abgebrochen – nichts gelöscht").into());
    }
    if !failed.is_empty() {
        lines.push(tr!("{n} Fehler beim Kopieren (Dateien bleiben auf der Karte):", n = failed.len()));
        lines.extend(failed.iter().take(10).cloned());
    }
    if !delete_failed.is_empty() {
        lines.push(trn!(delete_failed.len(), "{n} Datei nicht gelöscht:", "{n} Dateien nicht gelöscht:"));
        lines.extend(delete_failed.iter().take(10).cloned());
    }
    let ok = failed.is_empty() && delete_failed.is_empty() && !cancelled;
    // Einstellung kann sich während des Syncs geändert haben
    if let Some(c) = card_id.as_deref().and_then(|id| Config::load().ok()?.card(id).cloned()) {
        auto_eject = c.auto_eject;
    }
    if auto_eject && !ok {
        // Es liegen noch Dateien nur auf der Karte: nicht von selbst auswerfen
        lines.push(tr!("Karte wegen der Probleme nicht automatisch ausgeworfen").into());
        auto_eject = false;
    }
    let volume = card::volume_serial(root);
    if !cancelled {
        *LAST_SYNCED.lock().unwrap_or_else(|e| e.into_inner()) = volume.map(|s| (root.to_string(), s));
    }
    record_history(SyncHistoryInput {
        started,
        import_id,
        card_id: card_id.clone().unwrap_or_default(),
        card_name: card_name.clone(),
        drive: root.to_string(),
        event: event.clone(),
        plan: &plan,
        results: &results,
        deleted: &deleted_srcs,
        delete_failed: &delete_failed,
        failed: &failed,
        cancelled,
        ok,
    });
    let title = if ok { tr!("{card}: Sync abgeschlossen", card = &card_name) } else { tr!("{card}: Sync mit Problemen", card = &card_name) };
    let popup_open = ui.as_mut().is_some_and(|u| u.is_open());
    send(&mut ui, ToUi::Done { title: title.clone(), lines: lines.clone(), ok, drive: root.to_string(), auto_eject });
    notify(&title, &lines.iter().take(3).cloned().collect::<Vec<_>>().join("\n"));
    if auto_eject && !popup_open {
        // Popup schon geschlossen: hier auswerfen, sonst macht es das Popup nach der Wartezeit
        match card::eject(root, volume) {
            Ok(()) => notify(&card_name, tr!("SD-Karte ausgeworfen – du kannst sie jetzt entnehmen.")),
            Err(e) => notify(&card_name, &tr!("SD-Karte nicht ausgeworfen: {e}", e)),
        }
    }
    log::info!("{title}: {}", lines.join(" | "));

    // Wird in der Konfiguration gespeichert – in der Sprache, die beim Sync eingestellt war
    let stamp = chrono::Local::now().format(tr!("%d.%m.%Y %H:%M")).to_string();
    let problems = if ok { "" } else { tr!(", mit Fehlern") };
    let summary = trn!(copied + present, "{stamp}, {card}, {n} Datei{problems}", "{stamp}, {card}, {n} Dateien{problems}", stamp, card = &card_name, problems);
    Config::update(|c| {
        c.last_sync = summary.clone();
        c.remember_event(&event);
        if let Some(id) = &card_id {
            if let Some(card) = c.card_mut(id) {
                if !serial.is_empty() && !card.camera_serials.contains(&serial) {
                    card.camera_serials.push(serial.clone());
                }
                if let Some(p) = remember_policy {
                    card.delete_policy = p;
                }
            }
        }
    })?;
    Ok(Some(idle_text(&summary)))
}

/// Ereignis-Vorschläge für das Popup: ohne Ereignisse, die nur aus ausgeblendeten Ordnern
/// stammen. Ohne Library (oder bei Fehlern) keine Vorschläge, damit nichts durchrutscht.
fn visible_event_history(cfg: &Config) -> Vec<String> {
    let filtered = fotocore::library::Library::open_default()
        .and_then(|lib| fotocore::hidden::visible_events(&lib.conn, cfg.event_history.clone(), fotocore::hidden::revealed()));
    filtered.unwrap_or_else(|e| {
        log::warn!("Ereignis-Vorschläge filtern: {e:#}");
        Vec::new()
    })
}
