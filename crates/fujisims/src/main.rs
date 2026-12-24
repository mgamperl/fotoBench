//! fujiSims – Sammlung von Fuji-Looks (Filmsimulation samt aller Bildeinstellungen): Rezepte aus
//! kopiertem Text übernehmen, bearbeiten und mit den Profilen C1–C7 der Kamera tauschen.
//! Die Sammlung (`looks.json`, `fotocore::fuji_look`) teilt es sich mit fotoLib, das daraus die
//! Namen der Looks nimmt.
//!
//! Aufruf: `fujisims.exe [--look <schlüssel>] [--fresh]` (`--look`: diesen Look zeigen bzw. als
//! neues Profil anlegen, so startet es fotoLib; `--fresh`: Testmodus, `fotocore::testmode`)
//!
//! Screenshot-Hook `FUJISIMS_SHOTS=<ordner>`: Hauptfenster, Rezept einfügen, Rückfrage vor dem
//! Schreiben, Sicherungen – mit erfundener Sammlung und nachgebauter Kamera, speichert nichts.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod camera;
mod style;
mod ui;
#[cfg(windows)]
mod wpd;

fn main() -> eframe::Result {
    // Testmodus zuerst: lenkt alle Speicherorte um
    fotocore::testmode::init();
    let log_dir = fotocore::paths::log_dir();
    let _ = std::fs::create_dir_all(&log_dir);
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(log_dir.join("fujisims.log")) {
        let cfg = simplelog::ConfigBuilder::new().set_time_format_rfc3339().set_time_offset_to_local().unwrap_or_else(|b| b).build();
        let _ = simplelog::WriteLogger::init(log::LevelFilter::Info, cfg, f);
    }
    fotocore::i18n::init();
    let mut look = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--look" {
            look = args.next().and_then(|k| fotocore::fuji_look::Recipe::from_key(&k));
        }
    }
    log::info!("fujiSims gestartet");
    ui::run(look)
}
