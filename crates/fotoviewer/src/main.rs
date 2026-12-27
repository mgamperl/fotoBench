#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! fotoViewer – schneller Bildbetrachter.
//!
//! * `fotoviewer <datei>` – Bild anzeigen, im Ordner navigieren
//! * `fotoviewer --register` / `--unregister` – als Bildbetrachter eintragen/austragen
//!   (`--quiet`: ohne Meldung, für Installer)
//! * `--fresh` – Testmodus wie beim ersten Start (siehe `fotocore::testmode`)

mod app;
mod loader;
#[cfg(windows)]
mod shell;
#[cfg(not(windows))]
#[path = "shell_unix.rs"]
mod shell;
mod theme;

use std::path::PathBuf;
use std::time::Instant;

use eframe::egui;
use fotocore::tr;

fn main() {
    let started = Instant::now();
    // Testmodus (`--fresh`) zuerst: lenkt alle Speicherorte auf den Testordner um
    fotocore::testmode::init();
    fotocore::i18n::init();
    let args: Vec<String> = std::env::args().skip(1).filter(|a| a != fotocore::testmode::FLAG).collect();
    // `--quiet`: ohne Meldungsfenster und ohne die Windows-Einstellungen zu öffnen (Installer)
    let quiet = args.iter().any(|a| a == "--quiet");
    match args.first().map(String::as_str) {
        Some("--register") => {
            match shell::register() {
                Ok(()) if quiet => {}
                Err(e) if quiet => eprintln!("Registrierung fehlgeschlagen: {e:#}"),
                Ok(()) => {
                    shell::open_default_apps_settings();
                    // Erklärung in der aktuellen Sprache
                    shell::message_box("fotoViewer", tr!("fotoViewer ist jetzt als Bildbetrachter eingetragen.\n\n\
Windows 11 lässt Programme das Standardprogramm nicht selbst setzen. Die Einstellungen \
werden gleich bei „Standard-Apps → fotoViewer“ geöffnet:\n\n\
1. Oben auf „Standard festlegen“ klicken – dann ist fotoViewer für alle unterstützten \
Formate (JPG, PNG, HEIF, RAF …) Standard.\n\
2. Gibt es den Knopf nicht: in der Liste jede Endung (.jpg, .png, .heic, .raf …) anklicken \
und „fotoViewer“ wählen.\n\n\
Alternativ im Explorer: Rechtsklick auf ein Bild → Öffnen mit → Andere App auswählen → \
fotoViewer → „Immer“."), false);
                }
                Err(e) => shell::message_box("fotoViewer", &tr!("Registrierung fehlgeschlagen:\n{e}", e = format!("{e:#}")), true),
            }
            return;
        }
        Some("--unregister") => {
            match shell::unregister() {
                Ok(()) if quiet => {}
                Err(e) if quiet => eprintln!("Austragen fehlgeschlagen: {e:#}"),
                Ok(()) => shell::message_box("fotoViewer", tr!("fotoViewer wurde als Bildbetrachter ausgetragen."), false),
                Err(e) => shell::message_box("fotoViewer", &tr!("Fehler:\n{e}", e = format!("{e:#}")), true),
            }
            return;
        }
        _ => {}
    }
    // Weiteres Fenster aus fotoViewer heraus (siehe `app/window.rs`)
    let extra_window = args.iter().any(|a| a == app::window::FLAG_WINDOW);
    let on_top = args.iter().any(|a| a == app::window::FLAG_ON_TOP);
    let start = args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from);

    // Dekodieren beginnt sofort, parallel zum Aufbau des Fensters.
    let (loader, rx) = loader::Loader::start();
    if let Some(p) = &start {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.clone());
        loader.want_images(vec![loader::Job::Preview(p.clone()), loader::Job::Full(p)]);
    }

    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title("fotoViewer"))
            .with_inner_size([1280.0, 860.0])
            .with_min_inner_size([480.0, 320.0])
            .with_maximized(!extra_window)
            .with_window_level(if on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal })
            .with_icon(icon())),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "fotoViewer",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, loader, rx, start, started)))),
    ) {
        shell::message_box("fotoViewer", &tr!("Fenster konnte nicht geöffnet werden:\n{e}", e), true);
    }
}

/// Fenstersymbol (gleiches Motiv wie das eingebettete Programmsymbol).
fn icon() -> egui::IconData {
    egui::IconData { rgba: fotocore::appicon::rgba(fotocore::appicon::App::Viewer, 64), width: 64, height: 64 }
}
