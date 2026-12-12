#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use fotocore::meta;

mod backup;
mod backup_ui;
mod card;
mod config;
mod daemon;
mod drive_link;
mod history;
mod icon;
mod intro_ui;
mod ipc;
mod mcp;
mod reorg;
mod reorg_ui;
mod help_ui;
mod settings_ui;
mod style;
mod sync;
mod system;
mod ui;
mod updater;

use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};

fn init_log(name: &str) {
    let dir = config::log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{name}.log"));
    if std::fs::metadata(&path).map(|m| m.len() > 5_000_000).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join(format!("{name}.old.log")));
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        // Datum in jeder Zeile: so lässt sich das Protokoll nach Tagen kürzen (`fotocore::log_files`)
        let cfg = ConfigBuilder::new()
            .set_time_format_rfc3339()
            .set_time_offset_to_local()
            .unwrap_or_else(|b| b)
            .build();
        let _ = WriteLogger::init(LevelFilter::Info, cfg, file);
    }
}

/// Konsole des Aufrufers für Textausgaben verwenden (Release ist eine GUI-Anwendung).
fn attach_console() {
    #[cfg(windows)]
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    #[cfg(windows)]
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// `fotosync --plan K:` zeigt, wohin die Dateien kopiert würden (ändert nichts).
fn print_plan(root: &str) -> anyhow::Result<()> {
    attach_console();
    let root = if root.ends_with('\\') { root.to_string() } else { format!("{root}\\") };
    let cfg = config::Config::load()?;
    let files = card::scan(&root, &cfg);
    println!("Karte {root}: {} Dateien, ID-Datei: {:?}", files.len(), card::read_marker(&root));
    if let Some(f) = files.iter().find(|f| !f.is_video) {
        let m = meta::read(&f.path, false);
        println!("Kamera: {} {} · Seriennr. {:?} · Objektiv {:?} · ISO {}", m.make, m.model, m.serial, m.lens, m.iso);
    }
    for item in sync::plan(&files, &cfg, "", "Test")? {
        println!("{} -> {}  [{}]", item.src.display(), item.dest.display(), item.date_source);
    }
    Ok(())
}

fn add_backup(source: &str, drive: &str, target: &str) -> anyhow::Result<String> {
    let source = source.trim_end_matches('\\').to_string();
    anyhow::ensure!(std::path::Path::new(&source).is_dir(), "Quelle {source} fehlt");
    let mut root = drive.trim_end_matches('\\').to_string();
    root.push('\\');
    let info = backup::list_drives().into_iter().find(|d| d.root.eq_ignore_ascii_case(&root));
    let target = target.trim_matches('\\').to_string();
    anyhow::ensure!(!target.is_empty() && !target.contains(':'), "Zielordner ungültig");
    // Ist die Platte gerade nicht angeschlossen, wird sie beim nächsten Anstecken verknüpft.
    let drive_id = match &info {
        Some(i) => backup::ensure_drive_marker(&i.root)?,
        None => String::new(),
    };
    let letter = root.trim_end_matches('\\').to_ascii_uppercase();
    let name = std::path::Path::new(&source).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Backup".into());
    let cfg = config::Config::update(|c| {
        c.backup_setup_offered = true;
        let exists = c.backups.iter().any(|p| {
            p.target_folder.eq_ignore_ascii_case(&target)
                && ((!drive_id.is_empty() && p.drive_id == drive_id) || (drive_id.is_empty() && p.bind_drive_letter == letter))
        });
        if exists {
            return;
        }
        let id = blake3::hash(format!("{source}|{letter}|{target}").as_bytes()).to_hex()[..12].to_string();
        c.backups.push(config::BackupPair {
            id,
            name: name.clone(),
            source: source.clone(),
            drive_id: drive_id.clone(),
            drive_label: match &info {
                Some(i) if !i.label.is_empty() => i.label.clone(),
                _ => letter.clone(),
            },
            bind_drive_letter: if drive_id.is_empty() { letter.clone() } else { String::new() },
            target_folder: target.clone(),
            ..Default::default()
        });
    })?;
    Ok(format!("Backup-Paare: {}", cfg.backups.len()))
}

fn main() {
    // Testmodus (`--fresh`) zuerst: lenkt alle Speicherorte auf den Testordner um
    fotocore::testmode::init();
    fotocore::i18n::init();
    let args: Vec<String> = std::env::args().skip(1).filter(|a| a != fotocore::testmode::FLAG).collect();
    match args.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["--ui", "sync"] => {
            init_log("ui");
            if let Err(e) = ui::run_sync_popup() {
                log::error!("Popup: {e}");
            }
        }
        ["--ui", "intro"] => {
            init_log("ui");
            if let Err(e) = intro_ui::run() {
                log::error!("Einführung: {e}");
            }
        }
        ["--ui", "reorganize"] => {
            init_log("ui");
            if let Err(e) = reorg_ui::run() {
                log::error!("Umbenennen: {e}");
            }
        }
        ["--ui", "help", rest @ ..] => {
            init_log("ui");
            let tab = match rest {
                ["--tab", t] => t.to_string(),
                _ => "manual".into(),
            };
            if let Err(e) = help_ui::run(&tab) {
                log::error!("Hilfe: {e}");
            }
        }
        ["--ui", "settings", rest @ ..] => {
            init_log("ui");
            let tab = match rest {
                ["--tab", t] => t.to_string(),
                _ => "overview".into(),
            };
            if let Err(e) = settings_ui::run_settings(&tab) {
                log::error!("Einstellungen: {e}");
            }
        }
        ["--add-backup", source, drive, target] => {
            // Backup-Paar ohne Oberfläche anlegen: fotosync --add-backup <Quelle> <Laufwerk, z. B. W:\> <Zielordner>
            init_log("ui");
            match add_backup(source, drive, target) {
                Ok(msg) => log::info!("{msg}"),
                Err(e) => log::error!("--add-backup: {e:#}"),
            }
        }
        ["--autostart", state @ ("on" | "off")] => {
            // Vom Installer: Autostart ein-/ausschalten (Konfiguration und Eintrag im System)
            init_log("ui");
            let on = *state == "on";
            if let Err(e) = config::Config::update(|c| c.autostart = on).and_then(|_| system::set_autostart(on)) {
                log::error!("--autostart: {e:#}");
            }
        }
        ["--plan", root] => {
            if let Err(e) = print_plan(root) {
                eprintln!("Fehler: {e:#}");
            }
        }
        rest => {
            // Nach einem Update startet die neue Version, während die alte noch endet:
            // bis zu einer Minute auf die Einzelinstanz-Sperre warten.
            let mut single = system::single_instance();
            if rest.first() == Some(&"--after-update") {
                let t = std::time::Instant::now();
                while !single && t.elapsed() < std::time::Duration::from_secs(60) {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    single = system::single_instance();
                }
            }
            if !single {
                // läuft bereits -> Einstellungen öffnen
                daemon::open_settings();
                return;
            }
            init_log("fotosync");
            log::info!("fotoSync {} gestartet", env!("CARGO_PKG_VERSION"));
            if let Some(root) = fotocore::testmode::root() {
                log::info!("Testmodus: Daten in {}", root.display());
            }
            if let Err(e) = daemon::run() {
                log::error!("{e:#}");
                system::notify(fotocore::tr!("Fehler"), &format!("{e:#}"));
            }
        }
    }
}
