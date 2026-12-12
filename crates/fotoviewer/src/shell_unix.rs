//! Shell-Anbindung für macOS und Linux (Gegenstück zu `shell.rs` unter Windows):
//! Papierkorb, Drucken, Standardprogramm, Dateimanager, Meldungen.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

/// Verschiebt Dateien in den Papierkorb (ohne Rückfrage, rückgängig machbar).
pub fn trash(files: &[PathBuf]) -> Result<()> {
    fotocore::os::trash(files, false)
}

/// Druckt die Datei über CUPS (`lp`, Standarddrucker) – macOS und die meisten Linux-Systeme.
pub fn print(path: &Path) -> Result<()> {
    let status = std::process::Command::new("lp").arg(path).status().context("Drucken: „lp“ nicht gefunden (CUPS)")?;
    if !status.success() {
        bail!("Drucken fehlgeschlagen ({status})");
    }
    Ok(())
}

/// Öffnet die Datei mit dem Standardprogramm.
pub fn open_default(path: &Path) -> Result<()> {
    fotocore::os::open(path)
}

/// Zeigt die Datei im Dateimanager.
pub fn reveal(path: &Path) {
    if let Err(e) = fotocore::os::reveal(path) {
        eprintln!("{e:#}");
    }
}

/// Als Bildbetrachter eintragen: nur unter Windows (Registry). Unter macOS/Linux legt man
/// die Zuordnung im Finder („Informationen › Öffnen mit“) bzw. in der Desktop-Umgebung fest.
pub fn register() -> Result<()> {
    // Wird im Meldungsfenster angezeigt, daher übersetzt
    bail!("{}", fotocore::tr!("Die Registrierung als Bildbetrachter gibt es nur unter Windows. Unter macOS und Linux die Zuordnung im Dateimanager festlegen („Öffnen mit“)."))
}

pub fn unregister() -> Result<()> {
    register()
}

pub fn open_default_apps_settings() {}

/// Meldungsfenster (für --register ohne Konsole).
pub fn message_box(title: &str, text: &str, error: bool) {
    let level = if error { rfd::MessageLevel::Error } else { rfd::MessageLevel::Info };
    let _ = rfd::MessageDialog::new().set_title(title).set_description(text).set_level(level).show();
}
