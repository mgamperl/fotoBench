//! fotoLib – Fotos aus der fotoSync-Library schnell sichten, vergleichen und
//! bewerten. Bewertungen landen in XMP-Sidecars (Lightroom, digiKam, DxO, LightCraft).
//!
//! Aufruf: `fotolib.exe [--import <id> | --folder <pfad> | --album <id> | --all | <pfad>] [--select <datei>] [--fresh]`
//! (`--fresh`: Testmodus wie beim ersten Start, siehe `fotocore::testmode`)
//!
//! `FOTORATING_SHOTS=<ordner>` nimmt Bildschirmfotos aller Ansichten auf und beendet das Programm.
//! `FOTORATING_FACES_SHOTS=<ordner>` macht dasselbe für das Personen-Fenster.
//!
//! Gesichtserkennung (Crate `fotofaces`): YuNet + SFace über ONNX Runtime (statisch gelinkt),
//! GPU per DirectML – `DirectML.dll` liegt neben der exe (kopiert vom Build). Die Modelle werden
//! beim ersten Suchlauf in den Modellordner geladen (`fotocore::paths::model_dir`, `FOTOFACES_MODELS` lenkt um),
//! `FOTOFACES_CPU=1` erzwingt die CPU.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod db;
mod event;
mod faces;
mod folder_tree;
mod loader;
mod purge;
mod style;
mod ui;
mod writer;

/// Programmlogo als RGBA (gemeinsamer Stil der Foto-Programme, `fotocore::appicon`).
pub(crate) fn app_logo(size: u32) -> Vec<u8> {
    fotocore::appicon::rgba(fotocore::appicon::App::Lib, size)
}

use std::path::PathBuf;

/// Programmname (Fenstertitel, Log).
pub const APP_NAME: &str = "fotoLib";

/// Programmstart (für die Zeitmessung im Log).
pub static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Ergebnis eines beim Start ausgeführten Datenbank-Umzugs (zeigt das Einstellungsfenster an).
pub static STARTUP_MOVE: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();

/// Zeit seit Programmstart ins Log (Startzeit messen).
pub fn startup_mark(what: &str) {
    if let Some(t) = START.get() {
        log::info!("Start: {what} nach {} ms", t.elapsed().as_millis());
    }
}

fn main() -> eframe::Result {
    START.get_or_init(std::time::Instant::now);
    // Testmodus (`--fresh`) zuerst: lenkt alle Speicherorte auf den Testordner um
    fotocore::testmode::init();
    // Protokoll im (verlegbaren) Protokollordner, wie bei fotoSync
    let log_dir = fotocore::paths::log_dir();
    let log_path = log_dir.join("fotorating.log");
    let _ = std::fs::create_dir_all(&log_dir);
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
        // Datum in jeder Zeile, wie bei fotoSync (Kürzen nach Tagen: `fotocore::log_files`)
        let cfg = simplelog::ConfigBuilder::new()
            .set_time_format_rfc3339()
            .set_time_offset_to_local()
            .unwrap_or_else(|b| b)
            .build();
        let _ = simplelog::WriteLogger::init(log::LevelFilter::Info, cfg, f);
    }
    fotocore::i18n::init();
    // Vorgemerkten Umzug der Datenbank ausführen, bevor irgendetwas sie öffnet
    if let Some(r) = fotocore::relocate::run_pending_library_move() {
        let _ = STARTUP_MOVE.set(r.map_err(|e| format!("{e:#}")));
    }
    // Neu geladene KI-Modelle, die beim Laden gesperrt waren, jetzt einsetzen
    fotofaces::models::apply_pending();

    let mut start = None;
    let mut select = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--import" => start = args.next().and_then(|v| v.parse().ok()).map(db::Source::Import),
            "--album" => start = args.next().and_then(|v| v.parse().ok()).map(db::Source::Album),
            "--all" => start = Some(db::Source::All),
            "--folder" => start = args.next().map(|v| db::Source::Folder(folder_arg(&v))),
            // Datei auswählen und in der Lupe zeigen (z. B. aus fotoViewer)
            "--select" => {
                if let Some(f) = args.next() {
                    let f = PathBuf::from(fotocore::os::native_seps(&f));
                    let f = std::path::absolute(&f).unwrap_or(f);
                    if start.is_none() {
                        start = f.parent().map(|d| db::Source::Folder(folder_arg(&d.to_string_lossy())));
                    }
                    select = Some(f);
                }
            }
            _ if !a.starts_with('-') => start = Some(db::Source::Folder(folder_arg(&a))),
            _ => {}
        }
    }
    log::info!("{APP_NAME} gestartet, Quelle {start:?}, Auswahl {select:?}");
    ui::run(start, select)
}

/// Ordnerpfad wie in der Library gespeichert: Systemtrenner (Windows `\`), ohne
/// abschließenden Trenner.
fn folder_arg(a: &str) -> PathBuf {
    let s = fotocore::os::native_seps(a);
    let p = PathBuf::from(if s.len() > 1 { s.trim_end_matches(fotocore::os::SEP) } else { &s });
    std::path::absolute(&p).unwrap_or(p)
}
