//! Hilfe: statische HTML-Seiten (offline) für fotoLib, fotoViewer und fotoSync, deutsch in
//! `crates/core/help/`, englisch in `crates/core/help/en/` (gleiche Dateinamen, Bilder über
//! `../img/…` gemeinsam).
//!
//! `build.rs` bettet alle Dateien des Hilfe-Ordners ein (auch englische Seiten, die nach und
//! nach dazukommen). [`open`] entpackt sie nach `%APPDATA%\fotoSync\help\` (nur geänderte
//! Dateien) und öffnet die Seite in der Sprache der Oberfläche – gibt es sie englisch nicht,
//! die deutsche.

use std::path::PathBuf;

use anyhow::{Context, Result};

// Eingebettete Dateien: (Pfad relativ zum Hilfe-Ordner mit `/`, Inhalt), erzeugt von build.rs.
include!(concat!(env!("OUT_DIR"), "/help_files.rs"));

/// Einstiegsseite der Hilfe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Index,
    Rating,
    Viewer,
    Sync,
    Sims,
}

impl Page {
    pub fn file(self) -> &'static str {
        match self {
            Page::Index => "index.html",
            Page::Rating => "fotorating.html",
            Page::Viewer => "fotoviewer.html",
            Page::Sync => "fotosync.html",
            Page::Sims => "fujisims.html",
        }
    }

    /// Datei in der Sprache der Oberfläche, sonst die deutsche.
    pub fn localized(self) -> String {
        localized_in(self.file(), crate::i18n::lang())
    }
}

/// Alle eingebetteten Hilfedateien: (Pfad relativ zum Hilfe-Ordner mit `/`, Inhalt).
pub fn files() -> &'static [(&'static str, &'static [u8])] {
    FILES
}

/// Inhalt einer eingebetteten Hilfedatei (`img/x.jpg`, `en/index.html`).
pub fn file_data(name: &str) -> Option<&'static [u8]> {
    FILES.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}

/// Datei (`fotosync.html`) in der Sprache der Oberfläche, sonst die deutsche.
pub fn localized_file(file: &str) -> String {
    localized_in(file, crate::i18n::lang())
}

fn localized_in(file: &str, lang: crate::i18n::Lang) -> String {
    if lang == crate::i18n::Lang::En {
        let en = format!("en/{file}");
        if FILES.iter().any(|(n, _)| *n == en) {
            return en;
        }
    }
    file.to_string()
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
    open_file(&page.localized())
}

/// Entpackt die Hilfe und öffnet eine Datei daraus (`en/fotosync.html`) im Standardbrowser.
pub fn open_file(name: &str) -> Result<()> {
    // Pfad Stück für Stück zusammensetzen: „help\en/fotosync.html“ mit gemischten Trennern
    // versteht explorer.exe nicht und öffnet dann nur einen Ordner
    let mut path = extract()?;
    for part in name.split('/') {
        path.push(part);
    }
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

    /// Verweis `target` von der Seite `from` aus (beide relativ zum Hilfe-Ordner) auflösen.
    fn resolve(from: &str, target: &str) -> String {
        let mut parts: Vec<&str> = from.split('/').collect();
        parts.pop();
        for seg in target.split('/') {
            match seg {
                ".." => {
                    parts.pop();
                }
                "." | "" => {}
                s => parts.push(s),
            }
        }
        parts.join("/")
    }

    #[test]
    fn pages_and_links_exist() {
        let names: Vec<&str> = FILES.iter().map(|(n, _)| *n).collect();
        for p in [Page::Index, Page::Rating, Page::Viewer, Page::Sync] {
            assert!(names.contains(&p.file()), "{} fehlt", p.file());
        }
        // Alle lokalen Verweise (href/src) der Seiten – deutsch und, soweit schon vorhanden,
        // englisch – zeigen auf eingebettete Dateien
        for (name, data) in FILES.iter().filter(|(n, _)| n.ends_with(".html")) {
            let html = std::str::from_utf8(data).unwrap();
            for attr in ["href=\"", "src=\""] {
                for part in html.split(attr).skip(1) {
                    let target = part.split('"').next().unwrap();
                    let target = target.split('#').next().unwrap();
                    if target.is_empty() || target.contains(':') {
                        continue;
                    }
                    let full = resolve(name, target);
                    // Englische Seite, die noch nicht übersetzt ist: deutsche gibt es → nur melden
                    if let Some(de) = full.strip_prefix("en/")
                        && !names.contains(&full.as_str())
                        && names.contains(&de)
                    {
                        println!("{name}: englische Seite {full} fehlt noch");
                        continue;
                    }
                    assert!(names.contains(&full.as_str()), "{name}: Verweis auf {target} fehlt");
                }
            }
        }
    }

    #[test]
    fn english_page_or_german_fallback() {
        use crate::i18n::Lang;
        assert_eq!(localized_in("index.html", Lang::De), "index.html");
        assert_eq!(localized_in("gibt-es-nicht.html", Lang::En), "gibt-es-nicht.html");
        for p in [Page::Index, Page::Rating, Page::Viewer, Page::Sync] {
            let en = localized_in(p.file(), Lang::En);
            assert!(en == p.file() || en == format!("en/{}", p.file()));
        }
        assert_eq!(resolve("en/index.html", "../img/a.jpg"), "img/a.jpg");
        assert_eq!(resolve("en/index.html", "fotorating.html"), "en/fotorating.html");
    }
}
