//! Kaputte Bild- und Videodateien finden (fotoLib: Menü „Ansicht“ → „Kaputte Dateien suchen …“,
//! MCP `find_broken_files`).
//!
//! Geprüft wird nur, was schnell geht und sicher ist: Jede Datei der Library wird kurz
//! angelesen (die ersten 4 KB). Leere Dateien, Dateien, die am Anfang nur Nullen enthalten, und
//! Dateien ohne den zur Endung passenden Dateikopf (z. B. JPG ohne `FF D8 FF`) gelten als
//! kaputt – so etwas entsteht durch abgebrochene Kopien oder defekte Datenträger und lässt sich
//! in keinem Programm mehr öffnen. Passt der Kopf zu einem anderen Format (PNG mit Endung
//! `.jpeg`, JPEG mit `.heic`, Photoshop-Datei als `.jpg`), ist die Datei nicht kaputt, sondern
//! falsch benannt: das wird getrennt gemeldet und nie zum Löschen angeboten. Dateien mit unbekannter Endung und fehlende Dateien (z. B.
//! Laufwerk nicht angeschlossen) werden übersprungen. Es wird nichts verändert.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use rusqlite::Connection;

/// Was mit einer Datei nicht stimmt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// 0 Byte groß
    Empty,
    /// am Anfang nur Nullen (typisch für abgebrochene Kopien)
    Zeros,
    /// Dateikopf passt nicht zur Endung
    Header,
    /// lässt sich nicht lesen
    Unreadable(String),
    /// heil, aber mit falscher Endung – eigentlich dieses Format (z. B. „PNG“)
    WrongExt(String),
}

impl Problem {
    /// Kurze Beschreibung für Nutzer, `ext` z. B. „JPG“ (Oberflächensprache; auch im MCP).
    pub fn text(&self, ext: &str) -> String {
        use crate::tr;
        match self {
            Problem::Empty => tr!("leere Datei (0 Byte)").into(),
            Problem::Zeros => tr!("enthält am Anfang nur Nullen – Kopie vermutlich abgebrochen").into(),
            Problem::Header => tr!("kein gültiger {ext}-Dateikopf – lässt sich nicht öffnen", ext),
            Problem::Unreadable(e) => tr!("nicht lesbar: {e}", e),
            Problem::WrongExt(k) => tr!("eigentlich {kind} – nur die Endung .{ext} passt nicht, die Datei ist in Ordnung", kind = k, ext = ext.to_lowercase()),
        }
    }

    /// Wirklich kaputt (falsch benannte Dateien nicht).
    pub fn is_broken(&self) -> bool {
        !matches!(self, Problem::WrongExt(_))
    }
}

/// Eine kaputte Datei der Library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub stem: String,
    pub size: u64,
    pub problem: Problem,
    /// Andere, heile Dateien derselben Aufnahme (z. B. RAF zum kaputten JPG)
    pub others: Vec<PathBuf>,
}

impl Broken {
    pub fn text(&self) -> String {
        self.problem.text(&crate::group::ext_label(&self.path))
    }
}

/// Welches Format steckt laut Dateikopf wirklich in der Datei?
fn sniff(h: &[u8]) -> Option<&'static str> {
    let at = |i: usize, m: &[u8]| h.get(i..i + m.len()) == Some(m);
    let ftyp_brand = h.get(8..12).unwrap_or_default();
    Some(if at(0, &[0xFF, 0xD8, 0xFF]) {
        "JPEG"
    } else if at(0, b"\x89PNG") {
        "PNG"
    } else if at(0, b"GIF8") {
        "GIF"
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        "WebP"
    } else if at(0, b"BM") {
        "BMP"
    } else if at(0, b"8BPS") {
        "Photoshop (PSD)"
    } else if at(0, b"FUJIFILMCCD-RAW") {
        "RAF"
    } else if at(0, b"II*\0") || at(0, b"MM\0*") {
        "TIFF/RAW"
    } else if at(4, b"ftyp") && [b"heic", b"heix", b"mif1", b"msf1", b"hevc", b"avif"].iter().any(|b| ftyp_brand == *b) {
        "HEIF"
    } else if at(4, b"ftyp") || at(4, b"moov") || at(4, b"mdat") {
        "MP4/MOV-Video"
    } else if at(0, b"RIFF") && at(8, b"AVI ") {
        "AVI-Video"
    } else {
        return None;
    })
}

/// Passt der Dateikopf zur Endung? `None`: Endung unbekannt oder Format ohne feste Kennung.
fn header_ok(ext: &str, h: &[u8]) -> Option<bool> {
    let at = |i: usize, m: &[u8]| h.get(i..i + m.len()) == Some(m);
    let tiff = at(0, b"II*\0") || at(0, b"MM\0*") || at(0, b"II+\0") || at(0, b"MM\0+");
    let ftyp = at(4, b"ftyp");
    Some(match ext {
        "jpg" | "jpeg" | "jpe" | "jfif" => at(0, &[0xFF, 0xD8, 0xFF]),
        "png" => at(0, b"\x89PNG\r\n\x1a\n"),
        "gif" => at(0, b"GIF8"),
        "webp" => at(0, b"RIFF") && at(8, b"WEBP"),
        "bmp" | "dib" => at(0, b"BM"),
        "tif" | "tiff" => tiff,
        "heic" | "heif" | "hif" | "avif" | "cr3" => ftyp,
        "raf" => at(0, b"FUJIFILMCCD-RAW"),
        "dng" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "pef" | "srw" | "3fr" | "erf" | "cr2" => tiff,
        "orf" => tiff || at(0, b"IIRO") || at(0, b"IIRS") || at(0, b"MMOR"),
        "rw2" | "rwl" => at(0, b"IIU\0") || tiff,
        "mp4" | "m4v" | "mov" | "3gp" => [b"ftyp", b"wide", b"mdat", b"moov", b"free", b"skip", b"pnot"].iter().any(|a| at(4, *a)),
        "avi" => at(0, b"RIFF") && at(8, b"AVI "),
        "mkv" | "webm" => at(0, &[0x1A, 0x45, 0xDF, 0xA3]),
        "wmv" => at(0, &[0x30, 0x26, 0xB2, 0x75]),
        "mpg" | "mpeg" => at(0, &[0, 0, 1, 0xBA]) || at(0, &[0, 0, 1, 0xB3]),
        "mts" | "m2ts" => h.first() == Some(&0x47) || h.get(4) == Some(&0x47),
        _ => return None,
    })
}

/// Eine Datei prüfen. `Ok(None)`: in Ordnung oder nicht prüfbar; fehlende Dateien liefern
/// ebenfalls `None` (die gehören zur Pflege des Index, nicht hierher).
pub fn check_file(path: &Path) -> Option<Problem> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    // ohne bekannte Kennung gar nicht erst öffnen
    header_ok(&ext, &[])?;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Problem::Unreadable(e.to_string())),
    };
    let mut head = Vec::with_capacity(4096);
    if let Err(e) = (&mut f).take(4096).read_to_end(&mut head) {
        return Some(Problem::Unreadable(e.to_string()));
    }
    if head.is_empty() {
        return Some(Problem::Empty);
    }
    if head.iter().all(|&b| b == 0) {
        return Some(Problem::Zeros);
    }
    match header_ok(&ext, &head) {
        Some(false) if head.iter().take(16).all(|&b| b == 0) => Some(Problem::Zeros),
        Some(false) if let Some(k) = sniff(&head) => Some(Problem::WrongExt(k.into())),
        Some(false) => Some(Problem::Header),
        _ => None,
    }
}

/// Eine Datei der Library: Pfad, Ordner, Name ohne Endung.
pub type LibFile = (PathBuf, PathBuf, String);

/// Dateien der Library (ohne ausgeblendete, außer `reveal`), optional nur unter `folder`.
pub fn library_files(conn: &Connection, reveal: bool, folder: Option<&Path>) -> Result<Vec<LibFile>> {
    let vis = crate::hidden::group_visible_sql("f", reveal);
    let (cond, base) = match folder {
        // Bereich statt LIKE: nutzt den Index auf folder
        Some(d) => {
            let b = d.to_string_lossy().trim_end_matches('\\').to_string();
            ("(f.folder = ?1 OR (f.folder >= ?1 || '\\' AND f.folder < ?1 || ']'))", b)
        }
        None => ("?1 = ?1", String::new()),
    };
    let mut st = conn.prepare(&format!("SELECT f.path, f.folder, f.stem FROM files f WHERE {cond} AND {vis} ORDER BY f.folder, f.stem, f.path"))?;
    let rows = st.query_map([&base], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), PathBuf::from(r.get::<_, String>(1)?), r.get::<_, String>(2)?)))?;
    rows.collect::<std::result::Result<Vec<_>, _>>().context("Dateien der Library lesen")
}

/// Alle `files` prüfen; `progress(erledigt, gesamt)` regelmäßig, `cancel` bricht ab (dann mit
/// dem bis dahin Gefundenen).
pub fn scan(files: &[LibFile], cancel: &AtomicBool, progress: &dyn Fn(usize, usize)) -> Vec<Broken> {
    let mut found = Vec::new();
    for (i, (path, folder, stem)) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if let Some(problem) = check_file(path) {
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            found.push(Broken { path: path.clone(), folder: folder.clone(), stem: stem.clone(), size, problem, others: Vec::new() });
        }
        if i % 200 == 0 || i + 1 == files.len() {
            progress(i + 1, files.len());
        }
    }
    // heile Geschwister derselben Aufnahme (bestimmt, ob nur die Datei oder die Aufnahme wegkommt)
    let key = |f: &Path, s: &str| (f.to_string_lossy().to_lowercase(), s.to_lowercase());
    let mut by_group: HashMap<(String, String), Vec<&PathBuf>> = HashMap::new();
    for (p, f, s) in files {
        by_group.entry(key(f, s)).or_default().push(p);
    }
    let broken: Vec<PathBuf> = found.iter().map(|b| b.path.clone()).collect();
    for b in &mut found {
        b.others = by_group
            .get(&key(&b.folder, &b.stem))
            .into_iter()
            .flatten()
            .filter(|p| !broken.contains(p) && p.exists())
            .map(|p| (*p).clone())
            .collect();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotosync-integrity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_fn(32, 24, |x, y| image::Rgb([x as u8 * 8, y as u8 * 10, 128]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn finds_broken_files() {
        let d = dir("check");
        let ok = d.join("ok.jpg");
        std::fs::write(&ok, jpeg()).unwrap();
        assert_eq!(check_file(&ok), None);
        let empty = d.join("leer.jpg");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(check_file(&empty), Some(Problem::Empty));
        // wie im echten Fall: Nullen vorn, irgendwo später JPEG-Reste
        let mut z = vec![0u8; 5000];
        z.extend(jpeg());
        let zeros = d.join("nullen.JPG");
        std::fs::write(&zeros, &z).unwrap();
        assert_eq!(check_file(&zeros), Some(Problem::Zeros));
        let mut z16 = vec![0u8; 6];
        z16.extend([0xff; 4]);
        z16.extend(vec![0u8; 12]);
        std::fs::write(&zeros, &z16).unwrap();
        assert_eq!(check_file(&zeros), Some(Problem::Header));
        // falsche Endung: heil, nur anders benannt
        let png_as_jpg = d.join("bild.jpeg");
        std::fs::write(&png_as_jpg, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        let p = check_file(&png_as_jpg).unwrap();
        assert_eq!(p, Problem::WrongExt("PNG".into()));
        assert!(!p.is_broken());
        let jpg_as_heic = d.join("bild.heic");
        std::fs::write(&jpg_as_heic, jpeg()).unwrap();
        assert_eq!(check_file(&jpg_as_heic), Some(Problem::WrongExt("JPEG".into())));
        assert!(Problem::Header.is_broken());
        let junk = d.join("x.png");
        std::fs::write(&junk, b"hallo welt").unwrap();
        assert_eq!(check_file(&junk), Some(Problem::Header));
        let raf = d.join("a.RAF");
        std::fs::write(&raf, b"FUJIFILMCCD-RAW 0201FF383501").unwrap();
        assert_eq!(check_file(&raf), None);
        let tif = d.join("a.dng");
        std::fs::write(&tif, b"II*\0\x08\0\0\0").unwrap();
        assert_eq!(check_file(&tif), None);
        let heif = d.join("a.HIF");
        std::fs::write(&heif, b"\0\0\0\x18ftypheic").unwrap();
        assert_eq!(check_file(&heif), None);
        // unbekannte Endung und fehlende Datei: nicht prüfbar
        let txt = d.join("a.txt");
        std::fs::write(&txt, b"").unwrap();
        assert_eq!(check_file(&txt), None);
        assert_eq!(check_file(&d.join("fehlt.jpg")), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_library_with_siblings() {
        let d = dir("scan");
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let sub = d.join("20130906_Hamburg");
        std::fs::create_dir_all(&sub).unwrap();
        let put = |name: &str, data: &[u8]| {
            let p = sub.join(name);
            std::fs::write(&p, data).unwrap();
            let stem = p.file_stem().unwrap().to_string_lossy().to_string();
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, ?3, '', 'jpeg', 1, 0)",
                    rusqlite::params![p.to_string_lossy(), sub.to_string_lossy(), stem],
                )
                .unwrap();
            p
        };
        let raf = put("IMG_1.RAF", b"FUJIFILMCCD-RAW 0201");
        let bad = put("IMG_1.JPG", &[0u8; 100]);
        put("IMG_2.JPG", &jpeg());
        let alone = put("IMG_3.jpg", b"kaputt");
        let files = library_files(&lib.conn, false, Some(&d)).unwrap();
        assert_eq!(files.len(), 4);
        assert_eq!(library_files(&lib.conn, false, Some(&d.join("anders"))).unwrap().len(), 0);
        let found = scan(&files, &AtomicBool::new(false), &|_, _| {});
        assert_eq!(found.len(), 2);
        let b1 = found.iter().find(|b| b.path == bad).unwrap();
        assert_eq!(b1.problem, Problem::Zeros);
        assert_eq!(b1.others, vec![raf]);
        let b3 = found.iter().find(|b| b.path == alone).unwrap();
        assert_eq!(b3.problem, Problem::Header);
        assert!(b3.others.is_empty());
        assert!(b3.text().contains("JPG"));
        // Abbrechen liefert das bis dahin Gefundene
        assert!(scan(&files, &AtomicBool::new(true), &|_, _| {}).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
