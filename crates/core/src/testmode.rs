//! Testmodus „wie beim ersten Start“: fotoSync, fotoLib und fotoViewer laufen mit einem
//! eigenen, frischen Datenverzeichnis, die echten Daten und Einstellungen bleiben unberührt.
//!
//! Eingeschaltet über den Schalter `--fresh` oder die Umgebungsvariable `FOTOBENCH_FRESH=1`.
//! [`init`] muss als Erstes in `main` laufen (vor Logging, Sprache und allen Threads): Es lenkt
//! `APPDATA` und `LOCALAPPDATA` dieses Prozesses auf `%LOCALAPPDATA%\fotoSync-test\Roaming`
//! bzw. `…\Local` um. Damit landen Konfiguration, Datenbank, Vorschauen, Modelle und Logs
//! über [`crate::paths`] automatisch dort. Kindprozesse (Sync-Fenster, Einstellungen, fotoLib
//! aus dem Tray) erben die Variablen und laufen ebenfalls im Testmodus.
//!
//! Im Testmodus starten keine MCP-Server (`fotomcp::spawn`), fotoSync installiert keine Updates,
//! trägt keinen Autostart ein und verarbeitet SD-Karten nur, wenn das ausdrücklich erlaubt ist
//! ([`cards_allowed`]). Backups gibt es nur, wenn sie im Testmodus eingerichtet werden (die
//! frische Konfiguration hat keine).
//!
//! Zurücksetzen: [`request_reset`] merkt es vor, beim nächsten Start mit `--fresh` wird der
//! Testordner geleert (dann läuft dort noch kein anderes Programm des Testmodus).

use std::path::{Path, PathBuf};

/// Kommandozeilenschalter für den Testmodus.
pub const FLAG: &str = "--fresh";
/// Umgebungsvariable, die den Testmodus einschaltet (`1`).
pub const ENV: &str = "FOTOBENCH_FRESH";
/// Testordner des laufenden Testmodus (von [`init`] gesetzt, an Kindprozesse vererbt).
const ENV_ROOT: &str = "FOTOBENCH_TEST_ROOT";
/// Name des Testordners unter `%LOCALAPPDATA%`.
pub const DIR_NAME: &str = "fotoSync-test";
/// Merker im Testordner: beim nächsten Start leeren.
const RESET_FILE: &str = "reset.request";
/// Merker im Testordner: fotoSync darf im Testmodus SD-Karten verarbeiten.
const CARDS_FILE: &str = "sd-karten-erlaubt";

/// Schaltet den Testmodus ein, wenn `--fresh` oder `FOTOBENCH_FRESH=1` gesetzt ist, und gibt
/// `true` zurück. Muss vor jedem Zugriff auf Speicherorte und vor dem Start von Threads laufen.
pub fn init() -> bool {
    let flag = std::env::args().skip(1).any(|a| a == FLAG);
    let env = std::env::var(ENV).is_ok_and(|v| !v.is_empty() && v != "0");
    if !flag && !env {
        return false;
    }
    // Von einem Programm im Testmodus gestartet: dessen Ordner übernehmen, nie zurücksetzen
    let inherited = std::env::var_os(ENV_ROOT).map(PathBuf::from).filter(|p| p.is_absolute());
    let root = inherited.clone().unwrap_or_else(default_root);
    if inherited.is_none() && root.join(RESET_FILE).exists() {
        reset_dir(&root);
    }
    let roaming = root.join("Roaming");
    let local = root.join("Local");
    let _ = std::fs::create_dir_all(&roaming);
    let _ = std::fs::create_dir_all(&local);
    // SAFETY: läuft als Erstes in `main`, bevor weitere Threads existieren.
    unsafe {
        std::env::set_var(ENV, "1");
        std::env::set_var(ENV_ROOT, &root);
        std::env::set_var("APPDATA", &roaming);
        std::env::set_var("LOCALAPPDATA", &local);
        // Entwickler-Umleitung der Modelle gilt nicht: auch die Modelle kommen frisch
        std::env::remove_var("FOTOFACES_MODELS");
    }
    true
}

/// Testordner `%LOCALAPPDATA%\fotoSync-test` (aus dem echten `LOCALAPPDATA`, vor dem Umlenken).
fn default_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(DIR_NAME)
}

/// Testordner, wenn der Testmodus läuft.
pub fn root() -> Option<PathBuf> {
    std::env::var_os(ENV_ROOT).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Läuft dieses Programm im Testmodus?
pub fn active() -> bool {
    root().is_some()
}

/// Fenstertitel mit Zusatz „Testmodus“ (damit echte und Test-Fenster nicht verwechselt werden
/// und die Suche nach offenen Fenstern sie auseinanderhält).
pub fn title(t: &str) -> String {
    if active() { format!("{t} – {}", crate::tr!("Testmodus")) } else { t.to_string() }
}

/// Merkt das Zurücksetzen vor: Beim nächsten Start im Testmodus wird der Testordner geleert.
pub fn request_reset() -> anyhow::Result<()> {
    use anyhow::Context;
    let root = root().context("Testmodus ist nicht aktiv")?;
    std::fs::write(root.join(RESET_FILE), b"1").with_context(|| format!("{} schreiben", root.display()))?;
    Ok(())
}

/// Ist das Zurücksetzen vorgemerkt?
pub fn reset_requested() -> bool {
    root().is_some_and(|r| r.join(RESET_FILE).exists())
}

/// Leert den Testordner. Nur ein Ordner namens [`DIR_NAME`] wird angefasst.
fn reset_dir(root: &Path) {
    if root.file_name().is_none_or(|n| n != DIR_NAME) {
        log::warn!("Testordner {} hat einen unerwarteten Namen – nicht geleert", root.display());
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let r = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        if let Err(err) = r {
            // Logging läuft hier noch nicht; die Datei bleibt dann eben liegen
            eprintln!("Testordner leeren: {}: {err}", p.display());
        }
    }
}

/// Darf fotoSync im Testmodus SD-Karten verarbeiten? (Außerhalb des Testmodus immer.)
pub fn cards_allowed() -> bool {
    match root() {
        Some(r) => r.join(CARDS_FILE).exists(),
        None => true,
    }
}

/// SD-Karten im Testmodus erlauben oder sperren.
pub fn set_cards_allowed(on: bool) -> anyhow::Result<()> {
    let Some(r) = root() else { return Ok(()) };
    let f = r.join(CARDS_FILE);
    if on {
        std::fs::write(&f, b"1")?;
    } else if f.exists() {
        std::fs::remove_file(&f)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_only_touches_test_dir() {
        let base = std::env::temp_dir().join(format!("fotocore_testmode_{}", std::process::id()));
        let wrong = base.join("anders");
        std::fs::create_dir_all(wrong.join("Roaming")).unwrap();
        reset_dir(&wrong);
        assert!(wrong.join("Roaming").exists(), "fremder Ordner bleibt");
        let root = base.join(DIR_NAME);
        std::fs::create_dir_all(root.join("Roaming").join("fotoSync")).unwrap();
        std::fs::write(root.join(RESET_FILE), b"1").unwrap();
        reset_dir(&root);
        assert!(root.exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&base);
    }
}
