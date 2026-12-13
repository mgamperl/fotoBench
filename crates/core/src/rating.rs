//! Bewertungen einer Aufnahme lesen und schreiben – gemeinsam für fotoLib und fotoViewer.
//!
//! Eine Aufnahme ist `<ordner>\<stem>.*` (RAF + JPG + HIF …). Geschrieben wird immer
//! `<stem>.xmp`, vorhandene `<stem>.<ext>.xmp` werden mitgepflegt, für Greycard kommt
//! `<stem>.<RAW>.xmp` dazu ([`xmp::write_targets`]); optional wird die
//! Bewertung zusätzlich in Kamera-JPGs eingebettet. Gelesen wird die neueste Quelle,
//! dazu zählen auch Greycards eigene `.gcd` ([`crate::greycard`]). Die Library (`labels`) dient als
//! Zwischenspeicher für schnelles Filtern in fotoLib.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use rusqlite::params;

use crate::library::Library;
use crate::xmp::{self, ColorLabel, Extra, Labels};

fn mtime(p: &Path) -> Option<i64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

/// Sidecar, aus der gelesen wird, mit Änderungszeit: die zuletzt gespeicherte von
/// `<stem>.xmp` und `<stem>.<ext>.xmp` (bei gleicher Zeit `<stem>.xmp`). fotoLib
/// schreibt alle gleich; andere Programme ändern oft nur eine (LightCraft z. B.
/// `<stem>.JPG.xmp` für das JPG neben einem RAW).
pub fn newest_sidecar(folder: &Path, stem: &str, exts: &[String]) -> Option<(PathBuf, i64)> {
    let mut best: Option<(PathBuf, i64)> = None;
    for p in xmp::existing_sidecars(folder, stem, exts) {
        let mt = mtime(&p).unwrap_or(0);
        if best.as_ref().is_none_or(|(_, b)| mt > *b) {
            best = Some((p, mt));
        }
    }
    best
}

/// In einer XMP-Sidecar gesetzte Aufnahmezeit (`JJJJ-MM-TTTHH:MM:SS`, neueste Sidecar), z. B.
/// nach „EXIF-Daten ändern“ oder Lightrooms „Aufnahmezeit bearbeiten“. Gilt vor dem EXIF
/// der Bilddatei, damit sich die Library aus den Dateien wieder aufbauen lässt.
pub fn sidecar_taken(folder: &Path, stem: &str, exts: &[String]) -> Option<String> {
    sidecar_meta(folder, stem, exts)?.0
}

/// Aufnahmezeit und weitere Metadaten (Kamera, Objektiv …) aus der neuesten Sidecar, z. B.
/// nach „EXIF-Daten ändern“. `None`, wenn es keine lesbare Sidecar gibt.
pub fn sidecar_meta(folder: &Path, stem: &str, exts: &[String]) -> Option<(Option<String>, xmp::Meta)> {
    let (p, _) = newest_sidecar(folder, stem, exts)?;
    let text = std::fs::read_to_string(&p).ok()?;
    let taken = xmp::read_taken(&text).map_err(|e| log::debug!("{}: Aufnahmezeit lesen: {e:#}", p.display())).ok().flatten();
    let meta = xmp::read_meta(&text).map_err(|e| log::debug!("{}: Metadaten lesen: {e:#}", p.display())).ok()?;
    Some((taken, meta))
}

/// Kamera und Objektiv einer Datei: Werte aus der Sidecar ([`sidecar_meta`]) gelten vor dem
/// EXIF. Hersteller und Modell werden wie in den Filtern zusammengefasst
/// ([`crate::meta::camera_name`]).
pub fn camera_and_lens(exif_make: &str, exif_model: &str, exif_lens: &str, side: Option<&xmp::Meta>) -> (String, String) {
    let pick = |s: Option<&str>, e: &str| s.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(e.trim()).to_string();
    let make = pick(side.map(|m| m.make.as_str()), exif_make);
    let model = pick(side.map(|m| m.model.as_str()), exif_model);
    (crate::meta::camera_name(&make, &model), pick(side.map(|m| m.lens.as_str()), exif_lens))
}

/// Liest Kamera und Objektiv der Dateien einer Aufnahme neu (EXIF, Sidecar gilt vor) und
/// trägt sie in `files` und `exif_values` ein – nach „EXIF-Daten ändern“.
pub fn refresh_camera(lib: &Library, folder: &Path, stem: &str) -> Result<()> {
    let mut st = lib.conn.prepare("SELECT path, ext, mtime FROM files WHERE folder = ?1 AND stem = ?2 COLLATE NOCASE")?;
    let rows: Vec<(String, String, i64)> = st.query_map(params![folder.to_string_lossy(), stem], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    for (path, ext, mtime) in rows {
        let m = crate::meta::read(Path::new(&path), crate::library::Kind::from_ext(&ext) == crate::library::Kind::Video);
        let side = sidecar_meta(folder, stem, std::slice::from_ref(&ext)).map(|(_, m)| m);
        let (camera, lens) = camera_and_lens(&m.make, &m.model, &m.lens, side.as_ref());
        lib.conn.execute("UPDATE files SET camera = ?2, lens = ?3 WHERE path = ?1", params![path, camera, lens])?;
        let mut v = m.shot.unwrap_or_default();
        v.camera = camera;
        v.lens = lens;
        crate::exif_values::ensure_table(&lib.conn)?;
        crate::exif_values::store(&lib.conn, &path, mtime, &v)?;
    }
    Ok(())
}

/// Neueste Quelle für Bewertung und Stichwörter: XMP-Sidecars wie [`newest_sidecar`] und
/// Greycard-`.gcd` (bei gleicher Zeit gewinnt die XMP).
pub fn newest_source(folder: &Path, stem: &str, exts: &[String]) -> Option<(PathBuf, i64)> {
    let mut best = newest_sidecar(folder, stem, exts);
    for p in crate::greycard::existing_gcd(folder, stem, exts) {
        let mt = mtime(&p).unwrap_or(0);
        if best.as_ref().is_none_or(|(_, b)| mt > *b) {
            best = Some((p, mt));
        }
    }
    best
}

/// Bewertung und Stichwörter aus einer Quelle (XMP oder Greycard-`.gcd`).
pub fn read_source(path: &Path) -> Result<(Labels, Vec<String>)> {
    read_source_all(path).map(|(l, _, k)| (l, k))
}

/// Bewertung, Farbmarkierung und Stichwörter aus einer Quelle. Greycard-`.gcd` kennt keine
/// Farbe (dann [`ColorLabel::None`], siehe [`read_color`]).
pub fn read_source_all(path: &Path) -> Result<(Labels, ColorLabel, Vec<String>)> {
    if crate::greycard::is_gcd(path) {
        let m = crate::greycard::read_gcd_file(path)?;
        return Ok((m.labels, ColorLabel::None, m.keywords));
    }
    let text = std::fs::read_to_string(path)?;
    xmp::read_all(&text)
}

/// Farbmarkierung einer Aufnahme aus der neuesten XMP-Sidecar (`.gcd` zählt hier nicht).
pub fn read_color(folder: &Path, stem: &str, exts: &[String]) -> ColorLabel {
    newest_sidecar(folder, stem, exts)
        .and_then(|(p, _)| std::fs::read_to_string(p).ok())
        .and_then(|t| xmp::read_color(&t).ok())
        .unwrap_or_default()
}

/// Endungen der Dateien einer Aufnahme (ohne Punkt).
pub fn extensions(files: &[PathBuf]) -> Vec<String> {
    files.iter().filter_map(|f| f.extension().map(|e| e.to_string_lossy().to_string())).collect()
}

/// Bewertung einer Aufnahme aus der neuesten Sidecar bzw. Greycard-`.gcd` (None = keine).
pub fn read(folder: &Path, stem: &str, exts: &[String]) -> Option<Labels> {
    let (p, _) = newest_source(folder, stem, exts)?;
    read_source(&p).ok().map(|(l, _)| l)
}

/// Bewertung im Library-Zwischenspeicher ablegen (nach dem Schreiben der Sidecar).
pub fn store_labels(lib: &Library, folder: &Path, stem: &str, exts: &[String], l: &Labels) -> Result<()> {
    let mt = newest_source(folder, stem, exts).map_or(0, |(_, m)| m);
    store(&lib.conn, &folder.to_string_lossy(), stem, l, mt)
}

pub fn store(conn: &rusqlite::Connection, folder: &str, stem: &str, l: &Labels, xmp_mtime: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO labels (folder, stem, rating, pick, to_delete, xmp_mtime) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(folder, stem) DO UPDATE SET rating = excluded.rating, pick = excluded.pick,
           to_delete = excluded.to_delete, xmp_mtime = excluded.xmp_mtime",
        params![folder, stem, l.rating as i64, l.pick.to_i64(), l.to_delete as i64, xmp_mtime],
    )?;
    Ok(())
}

/// Farbmarkierung im Library-Zwischenspeicher ablegen.
pub fn store_color(conn: &rusqlite::Connection, folder: &str, stem: &str, c: ColorLabel) -> Result<()> {
    conn.execute(
        "INSERT INTO labels (folder, stem, color) VALUES (?1, ?2, ?3)
         ON CONFLICT(folder, stem) DO UPDATE SET color = excluded.color",
        params![folder, stem, c.to_i64()],
    )?;
    Ok(())
}

/// Bewertung samt Farbe ablegen (Abgleich mit den Sidecars).
pub fn store_with_color(conn: &rusqlite::Connection, folder: &str, stem: &str, l: &Labels, c: ColorLabel, xmp_mtime: i64) -> Result<()> {
    store(conn, folder, stem, l, xmp_mtime)?;
    store_color(conn, folder, stem, c)
}

/// Stichwort einer Aufnahme in der Library setzen bzw. entfernen (nach dem Schreiben der Sidecar).
pub fn store_keyword(conn: &rusqlite::Connection, folder: &str, stem: &str, keyword: &str, add: bool) -> Result<()> {
    if add {
        conn.execute("INSERT OR IGNORE INTO keywords (folder, stem, keyword) VALUES (?1, ?2, ?3)", params![folder, stem, keyword])?;
    } else {
        conn.execute("DELETE FROM keywords WHERE folder = ?1 AND stem = ?2 AND keyword = ?3", params![folder, stem, keyword])?;
    }
    Ok(())
}

/// Schreibt die Bewertung einer Aufnahme.
pub fn write(folder: &Path, stem: &str, exts: &[String], jpegs: &[PathBuf], labels: &Labels, embed_jpeg: bool, lib: Option<&Library>) -> Result<()> {
    write_with(folder, stem, exts, jpegs, labels, &Extra::default(), embed_jpeg, lib)
}

/// Wie [`write`], ändert zusätzlich Farbe bzw. ein Stichwort ([`Extra`]) – in den Sidecars
/// und in der Library.
#[allow(clippy::too_many_arguments)]
pub fn write_with(folder: &Path, stem: &str, exts: &[String], jpegs: &[PathBuf], labels: &Labels, extra: &Extra, embed_jpeg: bool, lib: Option<&Library>) -> Result<()> {
    let lock = xmp::sidecar_lock();
    for p in xmp::write_targets(folder, stem, exts, greycard_setting()) {
        xmp::write_sidecar_with(&p, labels, extra)?;
    }
    if embed_jpeg {
        for j in jpegs {
            xmp::embed_in_jpeg_file_with(j, labels, extra)?;
        }
    }
    drop(lock);
    if let Some(lib) = lib {
        store_labels(lib, folder, stem, exts, labels)?;
        let f = folder.to_string_lossy();
        if let Some(c) = extra.color {
            store_color(&lib.conn, &f, stem, c)?;
        }
        for (k, add) in &extra.keywords {
            let k = k.trim();
            if !k.is_empty() && !k.eq_ignore_ascii_case(xmp::TO_DELETE) {
                store_keyword(&lib.conn, &f, stem, k, *add)?;
            }
        }
        if let Some(t) = &extra.taken {
            lib.conn
                .execute("UPDATE files SET taken = ?3 WHERE folder = ?1 AND stem = ?2 COLLATE NOCASE", rusqlite::params![f, stem, t])
                .context("Aufnahmezeit in der Library speichern")?;
        }
        if [xmp::MetaField::Make, xmp::MetaField::Model, xmp::MetaField::Lens].iter().any(|f| extra.field(*f).is_some()) {
            refresh_camera(lib, folder, stem).context("Kamera/Objektiv in der Library speichern")?;
        }
    }
    Ok(())
}

/// Einstellung „Bewertung auch in JPGs einbetten“ aus fotoLib (`fotorating.toml`).
pub fn embed_jpeg_setting() -> bool {
    std::fs::read_to_string(crate::paths::app_dir().join("fotorating.toml"))
        .map(|s| s.lines().any(|l| l.split('#').next().unwrap_or("").replace(' ', "") == "embed_jpeg=true"))
        .unwrap_or(false)
}

/// Einstellung „Sidecar `<stem>.<RAW>.xmp` für Greycard anlegen“ (`greycard_xmp` in
/// `fotorating.toml`, Standard an).
pub fn greycard_setting() -> bool {
    std::fs::read_to_string(crate::paths::app_dir().join("fotorating.toml"))
        .map(|s| !s.lines().any(|l| l.split('#').next().unwrap_or("").replace(' ', "") == "greycard_xmp=false"))
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xmp::Pick;

    #[test]
    fn write_and_read_group() {
        let dir = std::env::temp_dir().join(format!("fotocore-rating-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // vorhandene <stem>.JPG.xmp wird mitgepflegt
        xmp::write_sidecar(&dir.join("A.JPG.xmp"), &Labels::default()).unwrap();
        let exts = vec!["RAF".to_string(), "JPG".to_string()];
        let l = Labels { rating: 4, pick: Pick::Accepted, to_delete: false };
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        write(&dir, "A", &exts, &[], &l, false, Some(&lib)).unwrap();
        assert_eq!(read(&dir, "A", &exts), Some(l));
        assert_eq!(xmp::read_file(&dir.join("A.JPG.xmp")).unwrap(), l);
        let r: i64 = lib.conn.query_row("SELECT rating FROM labels WHERE stem = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(r, 4);
        assert!(read(&dir, "B", &exts).is_none());
        // Farbe und Stichwort: Sidecar und Library
        let extra = Extra { color: Some(ColorLabel::Green), keywords: vec![("nsfw".into(), true)], ..Default::default() };
        write_with(&dir, "A", &exts, &[], &l, &extra, false, Some(&lib)).unwrap();
        assert_eq!(read_color(&dir, "A", &exts), ColorLabel::Green);
        let c: i64 = lib.conn.query_row("SELECT color FROM labels WHERE stem = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(c, ColorLabel::Green.to_i64());
        assert_eq!(crate::keywords::of_group_with(&lib.conn, &dir.to_string_lossy(), "A", true).unwrap(), ["nsfw"]);
        // mehrere Stichwort-Änderungen (umbenennen), toDelete wird nie als Stichwort gespeichert
        let ops = Extra { color: None, keywords: vec![("nsfw".into(), false), ("Urlaub".into(), true), ("toDelete".into(), true)], ..Default::default() };
        write_with(&dir, "A", &exts, &[], &l, &ops, false, Some(&lib)).unwrap();
        assert_eq!(crate::keywords::of_group_with(&lib.conn, &dir.to_string_lossy(), "A", true).unwrap(), ["Urlaub"]);
        assert_eq!(crate::keywords::read_group(&dir, "A", &exts).unwrap().keywords, ["Urlaub"]);
        // Sterne allein lassen die Farbe stehen
        write(&dir, "A", &exts, &[], &Labels { rating: 1, ..l }, false, Some(&lib)).unwrap();
        assert_eq!(read_color(&dir, "A", &exts), ColorLabel::Green);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_time_survives_rebuild() {
        let dir = std::env::temp_dir().join(format!("fotocore-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("A.JPG");
        std::fs::write(&jpg, b"kein echtes Bild").unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let meta = crate::meta::Meta { taken: chrono::NaiveDateTime::parse_from_str("2009-05-04T10:11:12", "%Y-%m-%dT%H:%M:%S").ok(), ..Default::default() };
        lib.upsert_file(&jpg, &meta, "", None).unwrap();
        let taken = || -> String { lib.conn.query_row("SELECT taken FROM files WHERE stem = 'A'", [], |r| r.get(0)).unwrap() };
        assert_eq!(taken(), "2009-05-04T10:11:12");
        let exts = vec!["JPG".to_string()];
        let extra = Extra { taken: Some("2019-05-04T10:11:12".into()), ..Default::default() };
        write_with(&dir, "A", &exts, &[], &Labels::default(), &extra, false, Some(&lib)).unwrap();
        assert_eq!(taken(), "2019-05-04T10:11:12");
        assert_eq!(sidecar_taken(&dir, "A", &exts).as_deref(), Some("2019-05-04T10:11:12"));
        // Neuaufbau aus den Dateien: die Sidecar gilt vor dem EXIF
        lib.conn.execute("DELETE FROM files", []).unwrap();
        lib.upsert_file(&jpg, &meta, "", None).unwrap();
        assert_eq!(taken(), "2019-05-04T10:11:12");
        // Kamera und Objektiv aus „EXIF-Daten ändern“: sofort und nach Neuaufbau in der Library
        let cam = || -> (String, String) { lib.conn.query_row("SELECT camera, lens FROM files WHERE stem = 'A'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap() };
        let fields = Extra { fields: vec![(xmp::MetaField::Make, "Otto".into()), (xmp::MetaField::Model, "Box 6x9".into()), (xmp::MetaField::Lens, "Achromat".into())], ..Default::default() };
        write_with(&dir, "A", &exts, &[], &Labels::default(), &fields, false, Some(&lib)).unwrap();
        assert_eq!(cam(), ("Otto Box 6x9".to_string(), "Achromat".to_string()));
        assert_eq!(crate::exif_values::read(&jpg).camera, "Otto Box 6x9");
        lib.conn.execute("DELETE FROM files", []).unwrap();
        lib.upsert_file(&jpg, &meta, "", None).unwrap();
        assert_eq!(cam(), ("Otto Box 6x9".to_string(), "Achromat".to_string()));
        assert_eq!(taken(), "2019-05-04T10:11:12", "Zeit bleibt beim Ändern anderer Felder");
        // die Bilddatei selbst ist unverändert
        assert_eq!(std::fs::read(&jpg).unwrap(), b"kein echtes Bild");
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
