//! Ereignis zu einem Ordner hinzufügen/ändern: `20261206` → `20261206_Weihnachtsmarkt`.
//!
//! Benennt den Ordner um und führt Library, Bewertungen und Vorschau-Cache nach.
//! Der passende Video-Ordner (gleiche Struktur unter dem Video-Ziel von fotoSync)
//! kann gleich mit umbenannt werden.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fotocore::library::Library;

/// Zerlegt einen Ordnernamen in Datum und Ereignis (`20261206_Markt` → `20261206`, `Markt`).
/// Ordner ohne Datum am Anfang: ganzer Name als Basis, kein Ereignis.
pub fn split_name(name: &str) -> (String, String) {
    let b = name.as_bytes();
    if b.len() >= 8 && b[..8].iter().all(u8::is_ascii_digit) {
        let rest = name[8..].trim_start_matches(['_', ' ', '-']).trim();
        (name[..8].to_string(), rest.to_string())
    } else {
        (name.to_string(), String::new())
    }
}

/// Neuer Ordnername aus Basis und Ereignis (leeres Ereignis = nur Basis).
pub fn new_name(base: &str, event: &str) -> String {
    // In Ordnernamen verbotene Zeichen weglassen, Leerraum zusammenfassen
    let cleaned: String = event.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()).collect();
    let ev = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let ev = ev.trim_matches(['.', '_', ' ']);
    if ev.is_empty() { base.to_string() } else { format!("{base}_{ev}") }
}

/// Ziel-Wurzeln aus der fotoSync-Konfiguration (Text vor dem ersten Platzhalter).
fn roots_from_config() -> Option<(String, String)> {
    let text = std::fs::read_to_string(fotocore::paths::app_dir().join("config.toml")).ok()?;
    let v: toml::Table = toml::from_str(&text).ok()?;
    let root = |k: &str| -> Option<String> {
        let s = v.get(k)?.as_str()?;
        let s = s.split('{').next()?.trim_end_matches('\\');
        (!s.is_empty()).then(|| s.to_string())
    };
    Some((root("photo_folder")?, root("video_folder")?))
}

/// Ereignisse, die in fotoSync zuletzt verwendet wurden, ohne solche, die nur aus
/// ausgeblendeten Ordnern stammen (für Vorschläge).
pub fn recent_visible_events(lib: &fotocore::library::Library) -> Vec<String> {
    fotocore::hidden::visible_events(&lib.conn, recent_events(), fotocore::hidden::revealed()).unwrap_or_else(|e| {
        log::warn!("Ereignis-Vorschläge filtern: {e:#}");
        Vec::new()
    })
}

/// Ereignisse, die in fotoSync zuletzt verwendet wurden (ungefiltert).
fn recent_events() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(fotocore::paths::app_dir().join("config.toml")) else { return Vec::new() };
    let Ok(v) = toml::from_str::<toml::Table>(&text) else { return Vec::new() };
    v.get("event_history")
        .and_then(|h| h.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Passender Video-Ordner zu einem Foto-Ordner, falls vorhanden.
pub fn video_counterpart(folder: &Path) -> Option<PathBuf> {
    let (photo, video) = roots_from_config()?;
    counterpart(folder, &photo, &video).filter(|p| p.is_dir())
}

fn counterpart(folder: &Path, photo_root: &str, video_root: &str) -> Option<PathBuf> {
    let f = folder.to_string_lossy();
    let prefix = format!("{}\\", photo_root.to_lowercase());
    if !f.to_lowercase().starts_with(&prefix) || photo_root.eq_ignore_ascii_case(video_root) {
        return None;
    }
    Some(PathBuf::from(format!("{video_root}\\{}", &f[prefix.len()..])))
}

/// Benennt `old` in `<eltern>\<name>` um und führt die Library nach. Gibt den neuen Pfad zurück.
pub fn rename_folder(lib: Option<&Library>, old: &Path, name: &str) -> Result<PathBuf> {
    let parent = old.parent().context("Ordner ohne übergeordneten Ordner")?;
    move_folder(lib, old, &parent.join(name))
}

/// Verschiebt bzw. benennt den Ordner `old` nach `new` (gleiches Laufwerk) und führt die
/// Library nach (Dateien, Bewertungen, Vorschauen). Gibt den neuen Pfad zurück.
pub fn move_folder(lib: Option<&Library>, old: &Path, new: &Path) -> Result<PathBuf> {
    let new = new.to_path_buf();
    if fotocore::library::path_under(&new, old) && !new.to_string_lossy().eq_ignore_ascii_case(&old.to_string_lossy()) {
        bail!("Ein Ordner kann nicht in sich selbst verschoben werden");
    }
    let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    if drive(old) != drive(&new) {
        bail!("Ordner lassen sich nur innerhalb desselben Laufwerks verschieben");
    }
    if new == old {
        return Ok(new);
    }
    let case_only = new.to_string_lossy().eq_ignore_ascii_case(&old.to_string_lossy());
    if new.exists() && !case_only {
        bail!("„{}“ gibt es schon", new.display());
    }
    // Kurz gesperrte Dateien (Vorschau wird gerade gelesen, Backup liest) abwarten
    let mut last = None;
    for attempt in 0..6 {
        match std::fs::rename(old, &new) {
            Ok(()) => {
                last = None;
                break;
            }
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(250 * (attempt + 1)));
            }
        }
    }
    if let Some(e) = last {
        bail!(
            "„{}“ konnte nicht umbenannt werden: {e}. Ist eine Datei daraus noch geöffnet (fotoViewer, Explorer, Backup)?",
            old.display()
        );
    }
    if let Some(lib) = lib {
        match lib.move_folder(old, &new) {
            Ok(moved) => {
                for (a, b) in moved {
                    fotocore::preview::move_cached(&a, &b);
                }
            }
            Err(e) => log::error!("Library nach Umbenennen {} → {}: {e:#}", old.display(), new.display()),
        }
        // Neues Ereignis als Stichwort (das alte bleibt stehen) – im Hintergrund, viele Sidecars
        let folder = new.clone();
        std::thread::spawn(move || {
            fotocore::os::background_thread();
            if let Ok(lib) = Library::open_default() {
                fotocore::event_keywords::apply_folders_if_enabled(&lib, &[folder]);
            }
        });
    }
    log::info!("Ordner verschoben/umbenannt: {} → {}", old.display(), new.display());
    Ok(new)
}

/// Ersetzt den Pfad-Anfang `old` durch `new` (für gespeicherte Ordnerlisten).
pub fn replace_prefix(p: &str, old: &Path, new: &Path) -> Option<String> {
    let o = old.to_string_lossy().trim_end_matches('\\').to_string();
    let lower = p.to_lowercase();
    let ol = o.to_lowercase();
    if lower == ol || lower.starts_with(&format!("{ol}\\")) {
        let n = new.to_string_lossy().trim_end_matches('\\').to_string();
        // Schreibweise wie gespeichert: Schlüssel (Kleinbuchstaben) bleiben klein
        let n = if p == lower { n.to_lowercase() } else { n };
        Some(format!("{n}{}", &p[o.len()..]))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_folder_into_other() {
        let d = std::env::temp_dir().join(format!("fotorating-movefolder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, dest) = (d.join("Urlaub"), d.join("2024"));
        std::fs::create_dir_all(src.join("Tag1")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let jpg = src.join("Tag1").join("A.JPG");
        std::fs::write(&jpg, b"kein echtes Bild").unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        lib.upsert_file(&jpg, &Default::default(), "", None).unwrap();
        // nicht in sich selbst, nicht über bestehende Ordner
        assert!(move_folder(Some(&lib), &src, &src.join("Tag1").join("Urlaub")).is_err());
        std::fs::create_dir_all(dest.join("Urlaub")).unwrap();
        assert!(move_folder(Some(&lib), &src, &dest.join("Urlaub")).is_err());
        std::fs::remove_dir(dest.join("Urlaub")).unwrap();
        let new = move_folder(Some(&lib), &src, &dest.join("Urlaub")).unwrap();
        let moved = new.join("Tag1").join("A.JPG");
        assert_eq!(std::fs::read(&moved).unwrap(), b"kein echtes Bild");
        assert!(!src.exists());
        let folder: String = lib.conn.query_row("SELECT folder FROM files", [], |r| r.get(0)).unwrap();
        assert_eq!(folder, new.join("Tag1").to_string_lossy());
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn names() {
        assert_eq!(split_name("20261206"), ("20261206".into(), "".into()));
        assert_eq!(split_name("20261206_Weihnachtsmarkt Wien"), ("20261206".into(), "Weihnachtsmarkt Wien".into()));
        assert_eq!(split_name("Urlaub"), ("Urlaub".into(), "".into()));
        assert_eq!(new_name("20261206", "  Markt: Wien? "), "20261206_Markt Wien");
        assert_eq!(new_name("20261206", ""), "20261206");
        assert_eq!(new_name("Urlaub", "Kreta"), "Urlaub_Kreta");
    }

    #[test]
    fn video_folder_mapping() {
        let f = Path::new(r"D:\Fotos\Fuji XT5\Catalog\2026\12\20261206");
        assert_eq!(
            counterpart(f, r"D:\Fotos\Fuji XT5\Catalog", r"D:\Fotos\Fuji XT5\Videos"),
            Some(PathBuf::from(r"D:\Fotos\Fuji XT5\Videos\2026\12\20261206"))
        );
        assert_eq!(counterpart(Path::new(r"E:\Anders\x"), r"D:\Fotos\Fuji XT5\Catalog", r"D:\V"), None);
    }

    #[test]
    fn prefix_replacement() {
        let old = Path::new(r"D:\C\2026\12\20261206");
        let new = Path::new(r"D:\C\2026\12\20261206_Markt");
        assert_eq!(replace_prefix(r"D:\C\2026\12\20261206", old, new).as_deref(), Some(r"D:\C\2026\12\20261206_Markt"));
        assert_eq!(replace_prefix(r"d:\c\2026\12\20261206", old, new).as_deref(), Some(r"d:\c\2026\12\20261206_markt"));
        assert_eq!(replace_prefix(r"D:\C\2026\12\20261206x", old, new), None);
    }

    #[test]
    fn rename_on_disk() {
        let dir = std::env::temp_dir().join(format!("fotorating-event-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let old = dir.join("20261206");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("A.JPG"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("20261207_Belegt")).unwrap();
        let new = rename_folder(None, &old, "20261206_Markt").unwrap();
        assert!(new.join("A.JPG").is_file());
        assert!(!old.exists());
        assert!(rename_folder(None, &new, "20261207_Belegt").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
