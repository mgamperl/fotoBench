//! Zum Löschen vorgemerkte Aufnahmen wirklich löschen – nur aus der Oberfläche
//! (der MCP-Server löscht nie Fotos).
//!
//! Pro Aufnahme werden zuerst die Bild-/Videodateien entfernt; nur wenn das bei allen
//! gelungen ist, folgen die Sidecars (`.xmp`, `.dop`, `.pp3`, Greycard-`.gcd`) und die Einträge der Aufnahme
//! (Bewertung, Stichwörter, Albumeinträge, Gesichter). Schlägt eine Datei fehl, bleibt die
//! Aufnahme samt Sidecar und Markierung erhalten und der Fehler wird gemeldet.
//!
//! Standard ist der Papierkorb (Windows, macOS, Linux/freedesktop). Laufwerke ohne Papierkorb (Netzlaufwerke, USB-
//! Sticks) werden endgültig gelöscht – das zeigt der Bestätigungsdialog vorher an.

use std::path::{Path, PathBuf};

use anyhow::Result;
use fotocore::library::Library;
use rusqlite::params;

use crate::db::Group;

/// Eine zu löschende Aufnahme.
#[derive(Debug, Clone)]
pub struct Item {
    pub folder: PathBuf,
    pub stem: String,
    /// Bild-/Videodateien (RAF, JPG, HIF …)
    pub media: Vec<PathBuf>,
    /// Sidecars der Aufnahme
    pub sidecars: Vec<PathBuf>,
    /// Schon vor dem Löschen frei gewordener Speicher (z. B. ersetzte schlechtere Fassung)
    pub freed: u64,
}

impl Item {
    pub fn of(g: &Group) -> Item {
        let media: Vec<PathBuf> = g.members.iter().map(|m| m.path.clone()).collect();
        let mut sidecars = fotocore::xmp::existing_sidecars(&g.folder, &g.stem, &g.extensions());
        for m in &media {
            for s in fotocore::group::sidecars(m, true) {
                if !sidecars.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(s.as_os_str())) {
                    sidecars.push(s);
                }
            }
        }
        Item { folder: g.folder.clone(), stem: g.stem.clone(), media, sidecars, freed: 0 }
    }

    /// Sidecars wie beim Anlegen plus alle, die es inzwischen auf der Platte gibt.
    pub fn sidecars_now(&self) -> Vec<PathBuf> {
        let exts: Vec<String> = self.media.iter().filter_map(|m| m.extension().map(|e| e.to_string_lossy().to_string())).collect();
        let mut v = self.sidecars.clone();
        let mut found = fotocore::xmp::existing_sidecars(&self.folder, &self.stem, &exts);
        for m in &self.media {
            found.extend(fotocore::group::sidecars(m, true));
        }
        for s in found {
            if !v.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(s.as_os_str())) {
                v.push(s);
            }
        }
        v
    }

    pub fn files(&self) -> impl Iterator<Item = &PathBuf> {
        self.media.iter().chain(&self.sidecars)
    }
}

/// Wie Dateien auf einem Laufwerk entfernt werden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Trash,
    Permanent,
}

/// Papierkorb gibt es unter Windows nur auf lokalen Festplatten (nicht auf Netzlaufwerken,
/// UNC-Pfaden oder Wechseldatenträgern), siehe [`fotocore::os::has_trash`].
pub fn method_for(path: &Path) -> Method {
    if fotocore::os::has_trash(path) { Method::Trash } else { Method::Permanent }
}

/// Zusammenfassung für den Bestätigungsdialog.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    pub groups: usize,
    pub media: usize,
    pub sidecars: usize,
    /// Dateien, die endgültig gelöscht werden (kein Papierkorb)
    pub permanent: usize,
    /// Laufwerke ohne Papierkorb (z. B. „W:“)
    pub permanent_drives: Vec<String>,
    /// Größe aller vorhandenen Dateien (frei werdender Speicher)
    pub bytes: u64,
}

pub fn summarize(items: &[Item], method: impl Fn(&Path) -> Method) -> Summary {
    let mut s = Summary { groups: items.len(), ..Default::default() };
    for it in items {
        s.media += it.media.len();
        s.sidecars += it.sidecars.len();
        for f in it.files() {
            s.bytes += std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
            if method(f) == Method::Permanent {
                s.permanent += 1;
                let d = drive_of(f);
                if !s.permanent_drives.contains(&d) {
                    s.permanent_drives.push(d);
                }
            }
        }
    }
    s
}

fn drive_of(p: &Path) -> String {
    match p.components().next() {
        Some(std::path::Component::Prefix(x)) => x.as_os_str().to_string_lossy().to_string(),
        _ => p.display().to_string(),
    }
}

/// Ergebnis eines Löschlaufs.
#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// vollständig gelöschte Aufnahmen
    pub groups: usize,
    /// entfernte Dateien (inkl. Sidecars)
    pub files: usize,
    pub trashed: usize,
    pub permanent: usize,
    /// Größe der entfernten Dateien
    pub bytes: u64,
    /// (Datei, Fehler)
    pub errors: Vec<(PathBuf, String)>,
}

/// Entfernt Dateien; gibt die fehlgeschlagenen mit Grund zurück. Bereits fehlende Dateien
/// zählen als entfernt.
pub type Remover<'a> = dyn FnMut(&[PathBuf]) -> Vec<(PathBuf, String)> + 'a;

/// Löscht die Aufnahmen mit `remove` und entfernt danach ihre Library-Einträge.
/// `progress(erledigt, gesamt)` nach jeder Aufnahme.
pub fn run(lib: &Library, items: &[Item], remove: &mut Remover, mut progress: impl FnMut(usize, usize)) -> Outcome {
    let mut out = Outcome::default();
    // Größe vor dem Entfernen merken: zählt, was danach weg ist
    let sizes = |files: &[PathBuf]| -> Vec<u64> { files.iter().map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).collect() };
    let freed = |files: &[PathBuf], sizes: &[u64]| -> u64 { files.iter().zip(sizes).filter(|(p, _)| !p.exists()).map(|(_, s)| s).sum() };
    for (i, it) in items.iter().enumerate() {
        let media_sizes = sizes(&it.media);
        let failed = remove(&it.media);
        out.bytes += freed(&it.media, &media_sizes);
        let gone: Vec<&PathBuf> = it.media.iter().filter(|p| !p.exists()).collect();
        out.files += gone.len();
        if let Err(e) = forget_files(lib, &gone) {
            out.errors.push((gone.first().map(|p| p.to_path_buf()).unwrap_or_default(), format!("Library: {e:#}")));
        }
        let rest = if failed.is_empty() && gone.len() == it.media.len() { remaining_media(lib, &it.folder, &it.stem) } else { Vec::new() };
        if failed.is_empty() && gone.len() == it.media.len() && !rest.is_empty() {
            // Andere Formate der Aufnahme bleiben (z. B. kaputtes JPG neben heiler RAF): dann
            // gehören XMP, Bewertung, Stichwörter und Alben weiter zu ihnen
            log::info!("Löschen: {} behält {} weitere Datei(en) samt Sidecars", it.folder.join(&it.stem).display(), rest.len());
        } else if failed.is_empty() && gone.len() == it.media.len() {
            // Sidecars jetzt neu ermitteln: seit dem Bestätigungsdialog können welche
            // entstanden sein (z. B. gerade geschriebene Markierung „zu löschen“)
            let sidecars = it.sidecars_now();
            let side_sizes = sizes(&sidecars);
            let failed_side = remove(&sidecars);
            out.bytes += freed(&sidecars, &side_sizes);
            out.files += sidecars.iter().filter(|p| !p.exists()).count();
            out.errors.extend(failed_side);
            match forget_group(lib, &it.folder, &it.stem) {
                Ok(()) => {
                    out.groups += 1;
                    out.bytes += it.freed;
                }
                Err(e) => out.errors.push((it.folder.join(&it.stem), format!("Library: {e:#}"))),
            }
        } else {
            out.errors.extend(failed);
            for p in it.media.iter().filter(|p| p.exists()) {
                if !out.errors.iter().any(|(q, _)| q == p) {
                    out.errors.push((p.clone(), fotocore::tr!("Datei ist noch vorhanden").into()));
                }
            }
        }
        progress(i + 1, items.len());
    }
    out
}

/// Noch vorhandene Bild-/Videodateien der Aufnahme laut Library (nur, was es auf der Platte gibt).
fn remaining_media(lib: &Library, folder: &Path, stem: &str) -> Vec<PathBuf> {
    let Ok(mut st) = lib.conn.prepare("SELECT path FROM files WHERE folder = ?1 AND stem = ?2") else { return Vec::new() };
    let rows = st.query_map(params![folder.to_string_lossy(), stem], |r| r.get::<_, String>(0));
    rows.map(|r| r.filter_map(|p| p.ok()).map(PathBuf::from).filter(|p| p.exists()).collect()).unwrap_or_default()
}

/// Einträge einzelner (gelöschter) Dateien aus der Library entfernen.
fn forget_files(lib: &Library, paths: &[&PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let tx = lib.conn.unchecked_transaction()?;
    for p in paths {
        let p = p.to_string_lossy();
        tx.execute("UPDATE persons SET cover_face = NULL WHERE cover_face IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
        tx.execute("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
        for t in ["faces", "face_scans", "analysis", "files"] {
            tx.execute(&format!("DELETE FROM {t} WHERE path = ?1"), [&p])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Einträge der ganzen Aufnahme (Bewertung, Stichwörter, Alben, Gesichter) entfernen.
fn forget_group(lib: &Library, folder: &Path, stem: &str) -> Result<()> {
    let f = folder.to_string_lossy();
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE persons SET cover_face = NULL WHERE cover_face IN (SELECT id FROM faces WHERE folder = ?1 AND stem = ?2)",
        params![f, stem],
    )?;
    tx.execute("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE folder = ?1 AND stem = ?2)", params![f, stem])?;
    for t in ["faces", "labels", "keywords", "album_items", "files"] {
        tx.execute(&format!("DELETE FROM {t} WHERE folder = ?1 AND stem = ?2"), params![f, stem])?;
    }
    tx.commit()?;
    Ok(())
}

/// Entfernt Dateien wirklich: auf Laufwerken mit Papierkorb dorthin, sonst endgültig.
/// Zählt in `counts` (Papierkorb, endgültig) mit.
pub fn remove_files(files: &[PathBuf], counts: &mut (usize, usize)) -> Vec<(PathBuf, String)> {
    let mut errors = Vec::new();
    let present: Vec<&PathBuf> = files.iter().filter(|p| p.exists()).collect();
    let (trash, perm): (Vec<&PathBuf>, Vec<&PathBuf>) = present.into_iter().partition(|p| method_for(p) == Method::Trash);
    if !trash.is_empty() {
        let res = shell_trash(&trash);
        for p in trash {
            if p.exists() {
                let why = match &res {
                    Err(e) => format!("{e:#}"),
                    Ok(()) => fotocore::tr!("konnte nicht in den Papierkorb verschoben werden").into(),
                };
                errors.push((p.clone(), why));
            } else {
                counts.0 += 1;
            }
        }
    }
    for p in perm {
        match std::fs::remove_file(p) {
            Ok(()) => counts.1 += 1,
            Err(e) => errors.push((p.clone(), e.to_string())),
        }
    }
    errors
}

/// Verschiebt Dateien in den Papierkorb (ohne Rückfrage, rückgängig machbar).
fn shell_trash(files: &[&PathBuf]) -> Result<()> {
    fotocore::os::trash(files, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{load_groups, Source};
    use fotocore::meta::Meta;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotorating-purge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn count(lib: &Library, sql: &str) -> i64 {
        lib.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Nur temporäre Dateien; gelöscht wird endgültig (kein echter Papierkorb im Test).
    #[test]
    fn purge_groups_files_and_library() {
        let d = tmpdir("run");
        let photos = d.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for n in ["A.RAF", "A.JPG", "A.xmp", "A.RAF.dop", "B.RAF", "B.JPG", "B.xmp", "C.JPG", "C.xmp"] {
            std::fs::write(photos.join(n), b"x").unwrap();
        }
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        let imp = lib.new_import("X-T5", "Test").unwrap();
        for n in ["A.RAF", "A.JPG", "B.RAF", "B.JPG", "C.JPG"] {
            lib.upsert_file(&photos.join(n), &Meta::default(), n, Some(imp)).unwrap();
        }
        let ps = photos.to_string_lossy().to_string();
        let now = "2026-12-07T10:00:00";
        lib.conn.execute("INSERT INTO albums (name, kind, created) VALUES ('Alb', 'static', ?1)", [now]).unwrap();
        lib.conn.execute("INSERT INTO persons (name, created) VALUES ('Erika', ?1)", [now]).unwrap();
        for stem in ["A", "B", "C"] {
            let jpg = photos.join(format!("{stem}.JPG")).to_string_lossy().to_string();
            lib.conn.execute("INSERT INTO labels (folder, stem, to_delete) VALUES (?1, ?2, 1)", params![ps, stem]).unwrap();
            lib.conn.execute("INSERT INTO keywords (folder, stem, keyword) VALUES (?1, ?2, 'x')", params![ps, stem]).unwrap();
            lib.conn.execute("INSERT INTO album_items (album_id, folder, stem, added) VALUES (1, ?1, ?2, ?3)", params![ps, stem, now]).unwrap();
            lib.conn.execute("INSERT INTO analysis (path, mtime) VALUES (?1, 1)", [&jpg]).unwrap();
            lib.conn.execute("INSERT INTO faces (path, folder, stem, x, y, w, h, person_id) VALUES (?1, ?2, ?3, 0, 0, 1, 1, 1)", params![jpg, ps, stem]).unwrap();
            lib.conn.execute("INSERT INTO face_rejections (face_id, person_id) VALUES (last_insert_rowid(), 1)", []).unwrap();
        }
        lib.conn.execute("UPDATE persons SET cover_face = (SELECT MIN(id) FROM faces)", []).unwrap();

        let gs = load_groups(&lib, &Source::Import(imp), &Default::default()).unwrap();
        let items: Vec<Item> = gs.iter().filter(|g| g.stem != "C").map(Item::of).collect();
        let a = items.iter().find(|i| i.stem == "A").unwrap();
        assert_eq!(a.media.len(), 2);
        assert_eq!(a.sidecars.len(), 2, "A.xmp und A.RAF.dop");

        // Zusammenfassung: Netzlaufwerk wird als „endgültig“ gemeldet
        let s = summarize(&items, |p| if p.to_string_lossy().contains("B.") { Method::Permanent } else { Method::Trash });
        assert_eq!((s.groups, s.media, s.sidecars, s.permanent), (2, 4, 3, 3));
        assert_eq!(s.permanent_drives.len(), 1);
        assert_eq!(s.bytes, 7, "je Datei 1 Byte");

        // B.RAF lässt sich nicht löschen (z. B. gesperrt): B bleibt samt Sidecar und Markierung
        let mut remove = |files: &[PathBuf]| -> Vec<(PathBuf, String)> {
            let mut err = Vec::new();
            for f in files {
                if f.file_name().unwrap() == "B.RAF" {
                    err.push((f.clone(), "gesperrt".into()));
                } else {
                    let _ = std::fs::remove_file(f);
                }
            }
            err
        };
        let mut steps = 0;
        let out = run(&lib, &items, &mut remove, |_, _| steps += 1);
        assert_eq!(steps, 2);
        assert_eq!(out.groups, 1);
        assert_eq!(out.files, 5, "A: 2 Bilder + 2 Sidecars, B: JPG");
        assert_eq!(out.bytes, 5, "nur wirklich entfernte Dateien zählen");
        assert_eq!(out.errors.len(), 1);
        assert!(out.errors[0].0.ends_with("B.RAF"));

        for n in ["A.RAF", "A.JPG", "A.xmp", "A.RAF.dop", "B.JPG"] {
            assert!(!photos.join(n).exists(), "{n} gelöscht");
        }
        for n in ["B.RAF", "B.xmp", "C.JPG", "C.xmp"] {
            assert!(photos.join(n).exists(), "{n} bleibt");
        }
        // Library: A ganz weg, von B nur das JPG, C unverändert
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM files"), 2);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM labels"), 2);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM keywords"), 2);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM album_items"), 2);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM faces"), 1, "B.JPG und A.JPG weg");
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM face_rejections"), 1);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM analysis"), 1);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM persons WHERE cover_face IS NULL"), 1);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM persons"), 1);
        let gs = load_groups(&lib, &Source::Import(imp), &Default::default()).unwrap();
        let stems: Vec<&str> = gs.iter().map(|g| g.stem.as_str()).collect();
        assert_eq!(stems.len(), 2);
        assert!(stems.contains(&"B") && stems.contains(&"C"));

        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Nur ein Format der Aufnahme löschen (kaputtes JPG): RAF, XMP und Einträge bleiben.
    #[test]
    fn single_file_keeps_rest_of_group() {
        let d = tmpdir("single");
        for n in ["A.RAF", "A.JPG", "A.xmp"] {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        for n in ["A.RAF", "A.JPG"] {
            lib.upsert_file(&d.join(n), &Meta::default(), n, None).unwrap();
        }
        let ds = d.to_string_lossy().to_string();
        lib.conn.execute("INSERT INTO labels (folder, stem, rating) VALUES (?1, 'A', 4)", [&ds]).unwrap();
        let items = vec![Item { folder: d.clone(), stem: "A".into(), media: vec![d.join("A.JPG")], sidecars: Vec::new(), freed: 0 }];
        let mut remove = |files: &[PathBuf]| -> Vec<(PathBuf, String)> {
            for f in files {
                let _ = std::fs::remove_file(f);
            }
            Vec::new()
        };
        let out = run(&lib, &items, &mut remove, |_, _| {});
        assert_eq!((out.groups, out.files, out.errors.len()), (0, 1, 0));
        assert!(!d.join("A.JPG").exists());
        assert!(d.join("A.RAF").exists() && d.join("A.xmp").exists());
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM files"), 1);
        assert_eq!(count(&lib, "SELECT COUNT(*) FROM labels"), 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn network_and_relative_paths_have_no_trash() {
        assert_eq!(method_for(Path::new(r"\\server\share\A.JPG")), Method::Permanent);
        assert_eq!(method_for(Path::new("relativ.jpg")), Method::Permanent);
    }

    /// Legt eine Testdatei in den echten Papierkorb – daher nur auf Wunsch:
    /// `cargo test -p fotorating purge_trash -- --ignored`
    #[test]
    #[ignore]
    fn purge_trash_real() {
        let d = tmpdir("trash");
        let f = d.join("fotorating-purge-test.txt");
        std::fs::write(&f, b"x").unwrap();
        let mut c = (0, 0);
        assert!(remove_files(std::slice::from_ref(&f), &mut c).is_empty());
        assert!(!f.exists());
        assert_eq!(c.0 + c.1, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
