//! Hilfe: statische HTML-Seiten (deutsch, offline) für fotoLib, fotoViewer und fotoSync.
//!
//! Die Seiten liegen in `crates/core/help/` und werden beim Bauen in die Programme
//! eingebettet. [`open`] entpackt sie nach `%APPDATA%\fotoSync\help\` (nur geänderte
//! Dateien) und öffnet die gewünschte Seite im Standardbrowser.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Eingebettete Dateien: (Pfad relativ zum Hilfe-Ordner, Inhalt).
macro_rules! files {
    ($($p:literal),* $(,)?) => { &[$(($p, include_bytes!(concat!("../help/", $p)) as &[u8])),*] };
}

const FILES: &[(&str, &[u8])] = files!(
    "index.html",
    "fotorating.html",
    "fotoviewer.html",
    "fotosync.html",
    "style.css",
    "img/rating-galerie.jpg",
    "img/rating-einzelbild.jpg",
    "img/rating-zoom.jpg",
    "img/rating-vergleich.jpg",
    "img/rating-tasten.jpg",
    "img/rating-suche.jpg",
    "img/rating-stichwort.jpg",
    "img/rating-album.jpg",
    "img/rating-export.jpg",
    "img/rating-vorgemerkte.jpg",
    "img/rating-entfernen.jpg",
    "img/rating-trenner.jpg",
    "img/rating-bilddaten.jpg",
    "img/rating-pfade.jpg",
    "img/rating-modelle.jpg",
    "img/viewer.jpg",
    "img/sync-uebersicht.jpg",
    "img/sync-benennung.jpg",
    "img/sync-karten.jpg",
    "img/sync-backup.jpg",
);

/// Einstiegsseite der Hilfe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Index,
    Rating,
    Viewer,
    Sync,
}

impl Page {
    pub fn file(self) -> &'static str {
        match self {
            Page::Index => "index.html",
            Page::Rating => "fotorating.html",
            Page::Viewer => "fotoviewer.html",
            Page::Sync => "fotosync.html",
        }
    }
}

/// `%APPDATA%\fotoSync\help`
pub fn dir() -> PathBuf {
    crate::paths::app_dir().join("help")
}

/// Entpackt die Hilfe (nur fehlende oder geänderte Dateien) und gibt den Ordner zurück.
pub fn extract() -> Result<PathBuf> {
    let d = dir();
    for (name, data) in FILES {
        let p = d.join(name);
        if std::fs::read(&p).is_ok_and(|old| old == *data) {
            continue;
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("{} anlegen", parent.display()))?;
        }
        std::fs::write(&p, data).with_context(|| format!("{} schreiben", p.display()))?;
    }
    Ok(d)
}

/// Entpackt die Hilfe und öffnet die Seite im Standardbrowser.
pub fn open(page: Page) -> Result<()> {
    let path = extract()?.join(page.file());
    log::info!("Hilfe öffnen: {}", path.display());
    crate::os::open(&path)
}

fn shown_path() -> PathBuf {
    crate::paths::app_dir().join("help-shown.txt")
}

/// Erster Start dieses Programms (`app`, z. B. „fotorating“)? Liefert genau einmal `true`
/// und merkt sich das in `%APPDATA%\fotoSync\help-shown.txt`.
pub fn first_start(app: &str) -> bool {
    let path = shown_path();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(|l| l.trim() == app) {
        return false;
    }
    let _ = std::fs::create_dir_all(crate::paths::app_dir());
    let _ = std::fs::write(&path, format!("{text}{app}\n"));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_and_links_exist() {
        let names: Vec<&str> = FILES.iter().map(|(n, _)| *n).collect();
        for p in [Page::Index, Page::Rating, Page::Viewer, Page::Sync] {
            assert!(names.contains(&p.file()), "{} fehlt", p.file());
        }
        // Alle lokalen Verweise (href/src) der Seiten zeigen auf eingebettete Dateien
        for (name, data) in FILES.iter().filter(|(n, _)| n.ends_with(".html")) {
            let html = std::str::from_utf8(data).unwrap();
            for attr in ["href=\"", "src=\""] {
                for part in html.split(attr).skip(1) {
                    let target = part.split('"').next().unwrap();
                    let target = target.split('#').next().unwrap();
                    if target.is_empty() || target.contains(':') {
                        continue;
                    }
                    assert!(names.contains(&target), "{name}: Verweis auf {target} fehlt");
                }
            }
        }
    }
}
