//! Gruppierung der Bilddateien eines Ordners.
//!
//! Dateien mit gleichem Namen ohne Endung (z. B. `DSCF0001.RAF` + `DSCF0001.JPG`
//! + `DSCF0001.HIF`) bilden **eine** Gruppe. Die Dateien einer Gruppe sind nach
//! Anzeige-Vorrang sortiert: JPG zuerst, dann andere Rasterformate, HEIF, RAW.
//!
//! Videos bilden immer eigene Gruppen (auch bei gleichem Namen wie ein Foto).
//! Sidecars (`.xmp`, `.dop`, `.pp3`) gehören nicht zu den Gruppen,
//! [`sidecars`] findet die zugehörigen Sidecars.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Art einer Bilddatei.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// JPEG
    Jpeg,
    /// PNG, GIF, WebP, BMP, TIFF, ICO …
    Raster,
    /// HEIF/HEIC/HIF/AVIF
    Heif,
    /// Kamera-RAW (RAF, DNG, CR3, NEF, ARW …)
    Raw,
    /// Video (MOV, MP4, MKV …)
    Video,
}

pub const JPEG_EXT: &[&str] = &["jpg", "jpeg", "jpe", "jfif"];
pub const RASTER_EXT: &[&str] = &["png", "gif", "webp", "bmp", "dib", "tif", "tiff", "ico", "jxr", "wdp"];
pub const HEIF_EXT: &[&str] = &["heic", "heif", "hif", "avif"];
pub const RAW_EXT: &[&str] = &[
    "raf", "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "pef", "srw", "raw", "rwl", "3fr",
    "iiq", "x3f", "erf", "mrw", "kdc", "dcr", "mos",
];

pub const VIDEO_EXT: &[&str] = &["mov", "mp4", "m4v", "avi", "mkv", "mts", "m2ts", "wmv", "webm", "mpg", "mpeg", "3gp"];

/// Alle unterstützten Bild-Endungen (klein geschrieben, ohne Videos).
pub fn all_extensions() -> impl Iterator<Item = &'static str> {
    JPEG_EXT.iter().chain(RASTER_EXT).chain(HEIF_EXT).chain(RAW_EXT).copied()
}

/// Video-Endungen (klein geschrieben).
pub fn video_extensions() -> impl Iterator<Item = &'static str> {
    VIDEO_EXT.iter().copied()
}

/// Ist die Datei ein Video (nach Endung)?
pub fn is_video(path: &Path) -> bool {
    kind_of(path) == Some(Kind::Video)
}

/// Art der Datei anhand der Endung, `None` für Nicht-Bilder/-Videos.
pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let e = ext.as_str();
    if JPEG_EXT.contains(&e) {
        Some(Kind::Jpeg)
    } else if RASTER_EXT.contains(&e) {
        Some(Kind::Raster)
    } else if HEIF_EXT.contains(&e) {
        Some(Kind::Heif)
    } else if RAW_EXT.contains(&e) {
        Some(Kind::Raw)
    } else if VIDEO_EXT.contains(&e) {
        Some(Kind::Video)
    } else {
        None
    }
}

/// Großgeschriebene Endung zur Anzeige ("JPG", "RAF").
pub fn ext_label(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
}

/// Dateien mit gleichem Namen ohne Endung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Name ohne Endung (Schreibweise der ersten Datei).
    pub stem: String,
    /// Mindestens eine Datei, nach Anzeige-Vorrang sortiert.
    pub files: Vec<PathBuf>,
}

impl Group {
    /// Ist die Gruppe ein Video?
    pub fn is_video(&self) -> bool {
        is_video(self.primary())
    }

    /// Standardmäßig angezeigte Datei (JPG vor HEIF vor RAW).
    pub fn primary(&self) -> &Path {
        &self.files[0]
    }

    /// Index einer Datei der Gruppe (Groß-/Kleinschreibung egal).
    pub fn position(&self, path: &Path) -> Option<usize> {
        let p = path.to_string_lossy().to_lowercase();
        self.files.iter().position(|f| f.to_string_lossy().to_lowercase() == p)
    }

    /// Kurzbeschreibung der Formate, z. B. "JPG+RAF".
    pub fn formats(&self) -> String {
        self.files.iter().map(|f| ext_label(f)).collect::<Vec<_>>().join("+")
    }
}

fn file_rank(path: &Path) -> (Kind, String) {
    (kind_of(path).unwrap_or(Kind::Raw), path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default())
}

/// Bildet Gruppen aus einer Liste von Bild- und Videodateien (alles andere wird
/// ignoriert) und sortiert sie natürlich nach Namen. Jedes Video ist eine eigene Gruppe.
pub fn group_files(files: impl IntoIterator<Item = PathBuf>) -> Vec<Group> {
    let mut map: std::collections::HashMap<(PathBuf, String), Group> = std::collections::HashMap::new();
    for f in files {
        let Some(kind) = kind_of(&f) else { continue };
        let Some(stem) = f.file_stem().map(|s| s.to_string_lossy().to_string()) else { continue };
        let dir = f.parent().map(Path::to_path_buf).unwrap_or_default();
        // Videos: Schlüssel mit Endung, damit sie nie mit Fotos verschmelzen
        let key = if kind == Kind::Video { f.file_name().unwrap_or_default().to_string_lossy().to_lowercase() + "|v" } else { stem.to_lowercase() };
        map.entry((dir, key)).or_insert_with(|| Group { stem, files: Vec::new() }).files.push(f);
    }
    let mut groups: Vec<Group> = map.into_values().collect();
    for g in &mut groups {
        g.files.sort_by_key(|f| file_rank(f));
    }
    // gleicher Name: Fotos vor Videos, dann nach Endung, zuletzt nach Ordner
    let name = |g: &Group| g.files[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    groups.sort_by(|a, b| {
        natural_cmp(&a.stem, &b.stem)
            .then_with(|| a.is_video().cmp(&b.is_video()))
            .then_with(|| natural_cmp(&name(a), &name(b)))
            .then_with(|| a.files[0].cmp(&b.files[0]))
    });
    groups
}

/// Liest einen Ordner (nicht rekursiv) und gruppiert die Bilddateien.
pub fn scan_dir(dir: &Path) -> std::io::Result<Vec<Group>> {
    let files = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path());
    Ok(group_files(files))
}

/// Vorhandene Sidecars zu einer Datei: `<datei>.xmp`, `<datei>.dop`, `<datei>.pp3`
/// und – wenn `with_stem` – auch `<stem>.xmp` / `<stem>.dop` (gemeinsam für die Gruppe),
/// dazu Greycards `<datei>.gcd` bzw. `.greycard/<datei>.gcd`.
pub fn sidecars(file: &Path, with_stem: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for ext in ["xmp", "dop", "pp3"] {
        out.push(file.with_file_name(format!("{name}.{ext}")));
        if with_stem {
            out.push(file.with_extension(ext));
        }
    }
    // Greycard: `<name>.gcd` bzw. `.greycard/<name>.gcd`
    out.extend(crate::greycard::gcd_candidates(file));
    out.retain(|p| p.is_file());
    out.dedup();
    out
}

/// Natürlicher Vergleich ("img2" < "img10"), ohne Beachtung der Groß-/Kleinschreibung.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (na, nb) = (take(&mut a), take(&mut b));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)).then_with(|| na.len().cmp(&nb.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_raw_and_jpeg() {
        let files = ["a/DSCF0002.RAF", "a/DSCF0001.RAF", "a/DSCF0001.JPG", "a/DSCF0001.xmp", "a/DSCF0001.HIF", "a/x.png", "a/notes.txt"]
            .map(PathBuf::from);
        let g = group_files(files);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].stem, "DSCF0001");
        assert_eq!(g[0].files, ["a/DSCF0001.JPG", "a/DSCF0001.HIF", "a/DSCF0001.RAF"].map(PathBuf::from));
        assert_eq!(g[0].formats(), "JPG+HIF+RAF");
        assert_eq!(g[1].primary(), Path::new("a/DSCF0002.RAF"));
        assert_eq!(g[2].stem, "x");
        assert_eq!(g[0].position(Path::new("a/dscf0001.raf")), Some(2));
    }

    #[test]
    fn videos_are_listed_as_own_groups() {
        let files = ["a/DSCF0003.MOV", "a/DSCF0003.JPG", "a/DSCF0002.JPG", "a/clip.mp4", "a/clip.MKV", "a/b.m2ts", "a/c.webm"].map(PathBuf::from);
        let g = group_files(files);
        let names: Vec<String> = g.iter().map(|g| g.primary().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(names, ["a/b.m2ts", "a/c.webm", "a/clip.MKV", "a/clip.mp4", "a/DSCF0002.JPG", "a/DSCF0003.JPG", "a/DSCF0003.MOV"]);
        assert!(g.iter().all(|g| g.files.len() == 1));
        assert!(g[0].is_video() && !g[4].is_video() && g[6].is_video());
    }

    #[test]
    fn video_detection() {
        for f in ["x.MOV", "x.mp4", "x.m4v", "x.avi", "x.mkv", "x.MTS", "x.m2ts", "x.wmv", "x.webm"] {
            assert!(is_video(Path::new(f)), "{f}");
            assert_eq!(kind_of(Path::new(f)), Some(Kind::Video));
        }
        for f in ["x.jpg", "x.raf", "x.xmp", "x", "x.mov.xmp"] {
            assert!(!is_video(Path::new(f)), "{f}");
        }
        // Registrierung als Bildbetrachter: keine Videos
        assert!(all_extensions().all(|e| !VIDEO_EXT.contains(&e)));
        assert!(video_extensions().any(|e| e == "mov"));
    }

    #[test]
    fn same_stem_in_other_dir_is_separate() {
        let g = group_files(["a/x.jpg", "b/x.raf"].map(PathBuf::from));
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["img10", "IMG2", "img1", "img02b"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["img1", "IMG2", "img02b", "img10"]);
    }

    #[test]
    fn finds_sidecars() {
        let dir = std::env::temp_dir().join(format!("fotocore_group_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["P1.RAF", "P1.xmp", "P1.RAF.dop", "P1.JPG"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let raf = dir.join("P1.RAF");
        let mut s = sidecars(&raf, true);
        s.sort();
        assert_eq!(s, vec![dir.join("P1.RAF.dop"), dir.join("P1.xmp")]);
        assert_eq!(sidecars(&raf, false), vec![dir.join("P1.RAF.dop")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
