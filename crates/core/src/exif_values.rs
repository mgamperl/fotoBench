//! Aufnahmedaten als Zahlen für Filter: Blende, Belichtungszeit, ISO, Brennweite (echt und
//! KB-äquivalent), Belichtungskorrektur, Blitz, Kamera, Objektiv, Belichtungsprogramm.
//!
//! Tabelle `exif_values` (eine Zeile pro Datei, Schlüssel `path` wie `files.path`) ist reiner
//! Index: die Werte stammen aus dem EXIF der Datei und lassen sich jederzeit neu auslesen.
//! Eine Zeile mit lauter `NULL` heißt „ausgelesen, aber keine Daten“ (z. B. PNG).
//!
//! Ablauf:
//! * Import: [`crate::meta::read`] liest die Werte gleich mit aus, `Library::upsert_file`
//!   speichert sie ([`store`]).
//! * Bestand: [`spawn_background`] trägt fehlende/veraltete Zeilen (andere `mtime`) im
//!   Hintergrund nach – niedrige Priorität, pausiert während Sync/Backup, Sperrdatei
//!   `exif-values.lock`, damit fotoSync und fotoLib nicht doppelt lesen.
//! * Filter: [`FILTERS`] meldet die Felder beim Filtergerüst ([`crate::filter`]) an.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use rusqlite::{params, Connection};

use crate::filter::{Field, Format, Kind, Source, GROUP_SHOOTING};
use crate::library::Library;
use crate::tk;

/// Zahlenwerte einer Datei (fehlende Angaben `None`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Values {
    pub aperture: Option<f64>,
    /// Belichtungszeit in Sekunden
    pub shutter_s: Option<f64>,
    pub iso: Option<i64>,
    pub focal_mm: Option<f64>,
    /// Brennweite umgerechnet auf Kleinbild (EXIF `FocalLengthIn35mmFilm`)
    pub focal35_mm: Option<f64>,
    /// Belichtungskorrektur in EV
    pub exposure_comp: Option<f64>,
    /// Blitz ausgelöst
    pub flash: Option<bool>,
    /// „FUJIFILM X-T5“
    pub camera: String,
    /// Objektiv (mit Hersteller, falls im Namen nicht enthalten)
    pub lens: String,
    /// Belichtungsprogramm (Manuell, Zeitautomatik …)
    pub program: String,
    /// Fuji-Look dieser Aufnahme, siehe [`crate::fuji_look`]
    pub look: Option<crate::fuji_look::Recipe>,
}

/// Noch auszulesen: neue und geänderte Bilder, dazu Fuji-Bilder von vor der Look-Erkennung.
/// Ohne `look_rev` gelesen und DR100 mit neutralen Tonwerten: könnte eine X-T6 mit Priorität
/// Dynamikbereich sein, die früher so gedeutet wurde (einmal neu lesen).
const PENDING: &str = "x.kind IN ('raw', 'jpeg', 'heif', 'png')
    AND (e.path IS NULL OR e.mtime <> x.mtime OR (e.look IS NULL AND e.camera LIKE 'FUJIFILM%')
      OR (e.look_rev IS NULL AND e.look LIKE '1:%,100,0,0,0,%'))";

/// Legt die Tabelle an.
pub fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS exif_values (
            path          TEXT PRIMARY KEY COLLATE NOCASE,
            mtime         INTEGER NOT NULL,      -- mtime der Datei beim Auslesen
            aperture      REAL,
            shutter_s     REAL,
            iso           INTEGER,
            focal_mm      REAL,
            focal35_mm    REAL,
            exposure_comp REAL,
            flash         INTEGER,               -- 1 ausgelöst, 0 nicht, NULL unbekannt
            camera        TEXT NOT NULL DEFAULT '',
            lens          TEXT NOT NULL DEFAULT '',
            program       TEXT NOT NULL DEFAULT '',
            look          TEXT,                  -- Schlüssel des Fuji-Looks, '' keiner, NULL nicht gelesen
            look_text     TEXT,                  -- dessen Kurzbeschreibung
            film          TEXT,                  -- Filmsimulation
            look_rev      TEXT                   -- Stand der Look-Erkennung, NULL = älter
        );",
    )?;
    // Ältere Datenbanken: Spalten nachrüsten. Öffnen zwei Programme zugleich, gewinnt eines.
    for col in ["look", "look_text", "film", "look_rev"] {
        let have: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('exif_values') WHERE name = ?1", [col], |r| r.get(0))?;
        if have == 0
            && let Err(e) = conn.execute_batch(&format!("ALTER TABLE exif_values ADD COLUMN {col} TEXT"))
            && !e.to_string().contains("duplicate column")
        {
            return Err(e);
        }
    }
    crate::fuji_look::ensure_table(conn)
}

/// Werte aus einem gelesenen EXIF-Block.
pub(crate) fn from_exif(exif: &exif::Exif) -> Values {
    let rational = |t| -> Option<f64> {
        match &exif.get_field(t, exif::In::PRIMARY)?.value {
            exif::Value::Rational(v) => v.first().map(|r| r.to_f64()),
            exif::Value::SRational(v) => v.first().map(|r| r.to_f64()),
            _ => None,
        }
        .filter(|v| v.is_finite())
    };
    let uint = |t| exif.get_field(t, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0));
    let text = |t| crate::meta::field_text(exif, t);
    let camera = crate::meta::camera_name(&text(exif::Tag::Make), &text(exif::Tag::Model));
    let lens_make = text(exif::Tag::LensMake);
    let mut lens = text(exif::Tag::LensModel);
    if !lens_make.is_empty() && !lens.is_empty() && !lens.to_lowercase().contains(&lens_make.to_lowercase()) {
        lens = format!("{lens_make} {lens}");
    }
    // Gespeichert (Filterwert) bleibt deutsch; angezeigt über `filter::choice_text`
    let program = match uint(exif::Tag::ExposureProgram) {
        Some(1) => tk!("Manuell"),
        Some(2) => tk!("Programmautomatik"),
        Some(3) => tk!("Zeitautomatik (A)"),
        Some(4) => tk!("Blendenautomatik (S)"),
        Some(5) => tk!("Kreativprogramm"),
        Some(6) => tk!("Actionprogramm"),
        Some(7) => tk!("Porträt"),
        Some(8) => tk!("Landschaft"),
        _ => "",
    };
    Values {
        aperture: rational(exif::Tag::FNumber).filter(|f| *f > 0.0),
        shutter_s: rational(exif::Tag::ExposureTime).filter(|t| *t > 0.0),
        iso: uint(exif::Tag::PhotographicSensitivity).filter(|i| *i > 0).map(|i| i as i64),
        focal_mm: rational(exif::Tag::FocalLength).filter(|f| *f > 0.0),
        focal35_mm: uint(exif::Tag::FocalLengthIn35mmFilm).filter(|f| *f > 0).map(|f| f as f64),
        exposure_comp: rational(exif::Tag::ExposureBiasValue).map(|e| (e * 100.0).round() / 100.0),
        flash: uint(exif::Tag::Flash).map(|v| v & 1 == 1),
        camera,
        lens,
        program: program.to_string(),
        look: crate::fuji_look::from_exif(exif),
    }
}

/// Liest die Werte einer Datei (leer, wenn sie kein EXIF hat).
/// Kamera und Objektiv aus der Sidecar („EXIF-Daten ändern“) gelten vor dem EXIF.
pub fn read(path: &Path) -> Values {
    let exif = crate::meta::open_exif(path);
    let mut v = exif.as_ref().map(from_exif).unwrap_or_default();
    let (Some(folder), Some(stem), Some(ext)) = (path.parent(), path.file_stem(), path.extension()) else { return v };
    if let Some((_, side)) = crate::rating::sidecar_meta(folder, &stem.to_string_lossy(), &[ext.to_string_lossy().to_string()]) {
        let text = |t| exif.as_ref().map(|e| crate::meta::field_text(e, t)).unwrap_or_default();
        let lens = if side.lens.is_empty() { v.lens.clone() } else { side.lens.clone() };
        (v.camera, v.lens) = crate::rating::camera_and_lens(&text(exif::Tag::Make), &text(exif::Tag::Model), &lens, Some(&side));
    }
    v
}

/// Speichert die Werte einer Datei (`mtime` wie in `files`).
pub fn store(conn: &Connection, path: &str, mtime: i64, v: &Values) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO exif_values (path, mtime, aperture, shutter_s, iso, focal_mm, focal35_mm, exposure_comp, flash, camera, lens, program, look, look_text, film, look_rev)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, '1')
         ON CONFLICT(path) DO UPDATE SET mtime = excluded.mtime, aperture = excluded.aperture, shutter_s = excluded.shutter_s,
           iso = excluded.iso, focal_mm = excluded.focal_mm, focal35_mm = excluded.focal35_mm, exposure_comp = excluded.exposure_comp,
           flash = excluded.flash, camera = excluded.camera, lens = excluded.lens, program = excluded.program,
           look = excluded.look, look_text = excluded.look_text, film = excluded.film, look_rev = excluded.look_rev",
    )?
    .execute(params![
        path,
        mtime,
        v.aperture,
        v.shutter_s,
        v.iso,
        v.focal_mm,
        v.focal35_mm,
        v.exposure_comp,
        v.flash.map(i64::from),
        v.camera,
        v.lens,
        v.program,
        v.look.as_ref().map(|l| l.key()).unwrap_or_default(),
        v.look.as_ref().map(|l| l.short()).unwrap_or_default(),
        v.look.as_ref().map(|l| crate::fuji_look::film_name(l.film)).unwrap_or_default()
    ])?;
    Ok(())
}

/// Fuji-Look einer Aufnahme aus der Datenbank: (Kurzbeschreibung, Name aus der Sammlung).
pub fn look_of(conn: &Connection, folder: &str, stem: &str) -> Result<Option<(String, Option<String>)>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .prepare_cached(
            "SELECT e.look_text, n.name FROM files x JOIN exif_values e ON e.path = x.path LEFT JOIN look_names n ON n.look = e.look
             WHERE x.folder = ?1 AND x.stem = ?2 AND e.look <> '' ORDER BY x.kind DESC LIMIT 1",
        )?
        .query_row([folder, stem], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// Dateien ohne (aktuelle) Werte, neueste zuerst. Videos haben kein EXIF.
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(PathBuf, i64)>> {
    let mut st = conn.prepare_cached(
        &format!("SELECT x.path, x.mtime FROM files x LEFT JOIN exif_values e ON e.path = x.path
         WHERE {PENDING}
         ORDER BY x.taken DESC LIMIT ?1"),
    )?;
    let rows = st.query_map([limit as i64], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Anzahl Dateien ohne Werte (für Statusanzeigen).
pub fn pending_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        &format!("SELECT COUNT(*) FROM files x LEFT JOIN exif_values e ON e.path = x.path
         WHERE {PENDING}"),
        [],
        |r| r.get(0),
    )?)
}

/// Ein Schritt des Nachtragens: liest bis zu `budget` Dateien. Nicht lesbare Dateien (Laufwerk
/// fehlt …) merkt sich `failed` und übergeht sie bis Programmende. Gibt die Zahl gelesener zurück.
pub fn step(lib: &Library, budget: usize, failed: &mut HashSet<PathBuf>, cancel: &AtomicBool) -> Result<usize> {
    let rows = crate::os::fetch_skipping(budget, |k| pending(&lib.conn, k), |t| failed.contains(&t.0))?;
    let mut out = Vec::new();
    for (path, mtime) in rows {
        if out.len() >= budget || cancel.load(Ordering::Relaxed) {
            break;
        }
        if failed.contains(&path) {
            continue;
        }
        // Datei nicht erreichbar: nicht als „ohne EXIF“ speichern, später erneut versuchen
        if !path.is_file() {
            failed.insert(path);
            continue;
        }
        out.push((path.clone(), mtime, read(&path)));
    }
    if out.is_empty() {
        return Ok(0);
    }
    let tx = lib.conn.unchecked_transaction()?;
    for (p, m, v) in &out {
        store(&tx, &p.to_string_lossy(), *m, v)?;
    }
    tx.commit()?;
    Ok(out.len())
}

/// Trägt die Werte für den Bestand auf einem Thread mit Hintergrund-Priorität nach.
/// `pause()` = gerade nicht arbeiten (Sync, Backup). `hold_lock`: Sperrdatei bis Programmende
/// behalten (fotoSync); sonst nur je Schritt (fotoLib arbeitet nur, solange fotoSync nicht läuft).
pub fn spawn_background(pause: impl Fn() -> bool + Send + 'static, hold_lock: bool) {
    let _ = std::thread::Builder::new().name("exif-values".into()).spawn(move || {
        crate::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(std::time::Duration::from_secs(25));
        let mut held: Option<std::fs::File> = None;
        let mut lib: Option<Library> = None;
        let mut failed = HashSet::new();
        let cancel = AtomicBool::new(false);
        let (mut total, mut started) = (0usize, std::time::Instant::now());
        loop {
            let mut wait = std::time::Duration::from_secs(60);
            if !pause() {
                let mut lock = if held.is_some() { None } else { crate::os::try_lock_file("exif-values.lock") };
                if hold_lock && lock.is_some() {
                    held = lock.take();
                }
                let have = held.is_some() || lock.is_some();
                if have && lib.is_none() {
                    lib = Library::open_default().map_err(|e| log::warn!("Aufnahmedaten: Library: {e:#}")).ok();
                }
                if have && let Some(l) = &lib {
                    match step(l, 50, &mut failed, &cancel) {
                        Ok(0) => {
                            if total > 0 {
                                log::info!("Aufnahmedaten: {total} Dateien in {:.0} s ausgelesen", started.elapsed().as_secs_f32());
                                total = 0;
                            }
                        }
                        Ok(n) => {
                            if total == 0 {
                                started = std::time::Instant::now();
                            }
                            total += n;
                            wait = std::time::Duration::from_millis(100);
                        }
                        Err(e) => log::warn!("Aufnahmedaten: {e:#}"),
                    }
                }
                drop(lock);
            }
            std::thread::sleep(wait);
        }
    });
}

const FROM: &str = "files x JOIN exif_values e ON e.path = x.path";

const fn range(key: &'static str, label: &'static str, help: &'static str, format: Format, log: bool, value: &'static str) -> Field {
    Field { key, label, group: GROUP_SHOOTING, help, kind: Kind::Range { format, log, bounds: None }, from: FROM, value }
}

const fn choice(key: &'static str, label: &'static str, help: &'static str, value: &'static str) -> Field {
    Field { key, label, group: GROUP_SHOOTING, help, kind: Kind::Choice, from: FROM, value }
}

/// Filterfelder der Aufnahmedaten (Schlüssel dauerhaft, siehe [`crate::filter`]).
pub static FILTERS: Source = Source {
    ensure: ensure_table,
    fields: &[
        range("aperture", tk!("Blende"), tk!("Blendenzahl (f/1,4 = offen, f/16 = geschlossen)"), Format::Aperture, true, "e.aperture"),
        range("shutter", tk!("Belichtungszeit"), tk!("Verschlusszeit in Sekunden, z. B. 1/250 oder 2"), Format::Shutter, true, "e.shutter_s"),
        range("iso", "ISO", tk!("Empfindlichkeit"), Format::Number { decimals: 0, unit: "" }, true, "e.iso"),
        range("focal", tk!("Brennweite"), tk!("Echte Brennweite des Objektivs"), Format::Number { decimals: 0, unit: "mm" }, true, "e.focal_mm"),
        range(
            "focal35",
            tk!("Brennweite (KB)"),
            tk!("Brennweite umgerechnet auf Kleinbild (Bildwinkel vergleichbar über Kameras hinweg)"),
            Format::Number { decimals: 0, unit: "mm" },
            true,
            "e.focal35_mm",
        ),
        range("exposure_comp", tk!("Belichtungskorrektur"), tk!("Belichtungskorrektur in Lichtwerten (EV)"), Format::Ev, false, "e.exposure_comp"),
        choice("camera", tk!("Kamera"), tk!("Kameramodell laut EXIF"), "e.camera"),
        choice("lens", tk!("Objektiv"), tk!("Objektiv laut EXIF"), "e.lens"),
        choice("program", tk!("Belichtungsprogramm"), tk!("Manuell, Zeitautomatik, Blendenautomatik …"), "e.program"),
        choice("film", tk!("Filmsimulation"), tk!("Fuji-Filmsimulation (Classic Chrome, Acros …)"), "e.film"),
        choice(
            "look",
            tk!("Fuji-Look"),
            tk!("Alle Bildeinstellungen zusammen: Name aus deiner Look-Sammlung, sonst die Einstellungen in Kurzform"),
            "COALESCE((SELECT n.name FROM look_names n WHERE n.look = e.look), e.look_text)",
        ),
        Field {
            key: "flash",
            label: tk!("Blitz"),
            group: GROUP_SHOOTING,
            help: tk!("Wurde der Blitz ausgelöst?"),
            kind: Kind::Bool { yes: tk!("ausgelöst"), no: tk!("nicht ausgelöst") },
            from: FROM,
            value: "e.flash",
        },
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Datenbank von vor der Look-Erkennung: Spalten kommen dazu, nur Fuji-Bilder werden neu gelesen.
    #[test]
    fn looks_in_old_database() {
        use crate::fuji_look::{Collection, Recipe, sync_names};
        let lib = Library::open(Path::new(":memory:")).unwrap();
        lib.conn
            .execute_batch(
                "DROP TABLE exif_values;
                 CREATE TABLE exif_values (path TEXT PRIMARY KEY COLLATE NOCASE, mtime INTEGER NOT NULL, aperture REAL, shutter_s REAL, iso INTEGER,
                   focal_mm REAL, focal35_mm REAL, exposure_comp REAL, flash INTEGER, camera TEXT NOT NULL DEFAULT '', lens TEXT NOT NULL DEFAULT '', program TEXT NOT NULL DEFAULT '');
                 INSERT INTO exif_values (path, mtime, camera) VALUES ('C:\\Fotos\\A.RAF', 1, 'FUJIFILM X-T5'), ('C:\\Fotos\\B.NEF', 1, 'NIKON Z 6');
                 INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES
                   ('C:\\Fotos\\A.RAF', 'C:\\Fotos', 'A', 'RAF', 'raw', 1, 1), ('C:\\Fotos\\B.NEF', 'C:\\Fotos', 'B', 'NEF', 'raw', 1, 1);",
            )
            .unwrap();
        ensure_table(&lib.conn).unwrap();
        ensure_table(&lib.conn).unwrap();
        assert_eq!(pending(&lib.conn, 9).unwrap().iter().map(|p| p.0.clone()).collect::<Vec<_>>(), [PathBuf::from("C:\\Fotos\\A.RAF")]);
        let look = Recipe { film: 0x0B, color: 20, ..Recipe::default() };
        store(&lib.conn, "C:\\Fotos\\A.RAF", 1, &Values { camera: "FUJIFILM X-T5".into(), look: Some(look.clone()), ..Values::default() }).unwrap();
        assert_eq!(pending_count(&lib.conn).unwrap(), 0);
        // Von einem älteren Programm gespeichertes DR100: genau einmal neu lesen
        let plain = Values { camera: "FUJIFILM X-T6".into(), look: Some(Recipe::default()), ..Values::default() };
        store(&lib.conn, "C:\\Fotos\\A.RAF", 1, &plain).unwrap();
        assert_eq!(pending_count(&lib.conn).unwrap(), 0);
        lib.conn.execute("UPDATE exif_values SET look_rev = NULL", []).unwrap();
        assert_eq!(pending_count(&lib.conn).unwrap(), 1);
        store(&lib.conn, "C:\\Fotos\\A.RAF", 1, &Values { camera: "FUJIFILM X-T5".into(), look: Some(look.clone()), ..Values::default() }).unwrap();
        assert_eq!(pending_count(&lib.conn).unwrap(), 0);
        let f = crate::filter::field("look").unwrap();
        assert_eq!(f.choices(&lib.conn, 9).unwrap(), [(look.short(), 1)]);
        let mut c = Collection::default();
        c.name_look(&look, "Straße");
        sync_names(&lib.conn, &c).unwrap();
        assert_eq!(f.choices(&lib.conn, 9).unwrap(), [("Straße".to_string(), 1)]);
        assert_eq!(look_of(&lib.conn, "C:\\Fotos", "A").unwrap(), Some((look.short(), Some("Straße".into()))));
        assert_eq!(look_of(&lib.conn, "C:\\Fotos", "B").unwrap(), None);
        // Schlüssel mit dem vorläufigen Forte-Chrome-Wert passen nach dem Abgleich wieder
        let forte = Recipe { film: crate::fuji_look::FILM_FORTE_CHROME, ..Recipe::default() };
        lib.conn.execute("UPDATE exif_values SET look = ?1 WHERE look <> ''", [forte.key().replace("1:21,", "1:64512,")]).unwrap();
        c.name_look(&forte, "Sommer");
        sync_names(&lib.conn, &c).unwrap();
        assert_eq!(f.choices(&lib.conn, 9).unwrap(), [("Sommer".to_string(), 1)]);
        assert_eq!(crate::filter::field("film").unwrap().choices(&lib.conn, 9).unwrap(), [("Classic Chrome".to_string(), 1)]);
    }

    /// Verteilung der Looks echter Dateien (nur lesend):
    /// `FOTOCORE_LOOKS=<ordner> cargo test -p fotocore real_looks -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_looks() {
        let Some(dir) = std::env::var_os("FOTOCORE_LOOKS") else { return };
        let (mut n, mut looks, mut stack) = (0, std::collections::BTreeMap::<String, usize>::new(), vec![PathBuf::from(dir)]);
        while let Some(d) = stack.pop() {
            let files: Vec<PathBuf> = std::fs::read_dir(&d).into_iter().flatten().flatten().map(|e| e.path()).collect();
            stack.extend(files.iter().filter(|p| p.is_dir()).cloned());
            for p in files.iter().filter(|p| p.extension().is_some_and(|e| ["raf", "jpg", "hif"].iter().any(|x| e.eq_ignore_ascii_case(x)))).step_by(25) {
                n += 1;
                let l = crate::fuji_look::read(p).map_or("–".to_string(), |r| r.short());
                *looks.entry(format!("{:?} {l}", p.extension().unwrap_or_default())).or_default() += 1;
            }
        }
        let mut v: Vec<_> = looks.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        println!("{n} Dateien, {} Looks", v.len());
        v.iter().take(60).for_each(|(l, c)| println!("{c:5} {l}"));
    }

    #[test]
    fn store_pending_and_import() {
        let dir = std::env::temp_dir().join(format!("fotocore-exifv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let a = dir.join("A.JPG");
        let b = dir.join("B.PNG");
        let v = dir.join("C.MP4");
        for p in [&a, &b, &v] {
            std::fs::write(p, b"x").unwrap();
        }
        // Import mit Werten (wie aus `meta::read`) speichert sie gleich mit
        let vals = Values { aperture: Some(2.8), iso: Some(800), flash: Some(false), lens: "XF33".into(), ..Values::default() };
        let meta = crate::meta::Meta { shot: Some(vals.clone()), ..Default::default() };
        lib.upsert_file(&a, &meta, "", None).unwrap();
        lib.upsert_file(&b, &crate::meta::Meta::default(), "", None).unwrap();
        lib.upsert_file(&v, &crate::meta::Meta::default(), "", None).unwrap();
        let pend: Vec<PathBuf> = pending(&lib.conn, 10).unwrap().into_iter().map(|p| p.0).collect();
        assert_eq!(pend, vec![b.clone()], "Video nie, A schon beim Import");
        assert_eq!(pending_count(&lib.conn).unwrap(), 1);
        let mut failed = HashSet::new();
        assert_eq!(step(&lib, 10, &mut failed, &AtomicBool::new(false)).unwrap(), 1);
        assert_eq!(pending_count(&lib.conn).unwrap(), 0);
        let (ap, iso, flash): (Option<f64>, Option<i64>, Option<i64>) =
            lib.conn.query_row("SELECT aperture, iso, flash FROM exif_values WHERE path = ?1", [a.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((ap, iso, flash), (Some(2.8), Some(800), Some(0)));
        // Geänderte Datei (andere mtime) wird neu gelesen
        lib.conn.execute("UPDATE files SET mtime = mtime + 1 WHERE path = ?1", [b.to_string_lossy()]).unwrap();
        assert_eq!(pending_count(&lib.conn).unwrap(), 1);
        // Fehlende Datei: nicht speichern, bis Programmende übergehen
        std::fs::remove_file(&b).unwrap();
        assert_eq!(step(&lib, 10, &mut failed, &AtomicBool::new(false)).unwrap(), 0);
        assert!(failed.contains(&b));
        // Verschieben/Entfernen eines Ordners nimmt die Werte mit
        let new = std::env::temp_dir().join(format!("fotocore-exifv-neu-{}", std::process::id()));
        lib.move_folder(&dir, &new).unwrap();
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM exif_values WHERE path = ?1", [new.join("A.JPG").to_string_lossy()], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        lib.remove_folder(&new).unwrap();
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM exif_values", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
