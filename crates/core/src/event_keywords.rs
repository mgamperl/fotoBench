//! Ereignis als Stichwort: Aufnahmen in einem Ordner mit Ereignis (`20130828_Hamburg`)
//! bekommen das Ereignis („Hamburg“) automatisch als Stichwort.
//!
//! * Welches Ereignis: der nächstgelegene Ordner im Pfad mit Ereignis ([`event_for`]), also
//!   zählt `20130828_Hamburg\auswahl` zu „Hamburg“; ein eigenes Ereignis im Unterordner
//!   (`20130828_Hamburg\20130829_Lübeck`) geht vor.
//! * Geschrieben wird in die XMP-Sidecars wie bei einer Bewertung ([`crate::rating::write_with`]):
//!   `dc:subject` immer, `lr:hierarchicalSubject` und `digiKam:TagsList` nur, wenn es sie in der
//!   Datei schon gibt (Lightroom, digiKam). Bewertung, Pick und Farbe bleiben, wie sie in der
//!   neuesten Quelle stehen. Kamera-JPGs werden nie verändert. Danach wird der Index nachgeführt.
//! * Es wird nur ergänzt, nie entfernt. Wird ein Ordner umbenannt, bleibt das alte
//!   Ereignis-Stichwort stehen: Ob es vom Automatismus kam oder von Hand gesetzt wurde, lässt
//!   sich aus der Sidecar nicht sicher ablesen.
//! * Erledigte Aufnahmen merkt sich die Tabelle `event_keywords` (Ordner + Stamm). Entfernt man
//!   das Stichwort von Hand, kommt es deshalb nicht wieder – erst nach Verschieben in einen
//!   anderen Ordner oder wenn die Library neu aufgebaut wird.
//! * Wann: direkt nach Import (fotoSync), Umsortieren/Verschieben ([`crate::resort`]) und
//!   Ereignis-Umbenennung (fotoLib) über [`apply_folders`]; für den Bestand im Hintergrund
//!   ([`spawn_background`], niedrige Priorität, Sperrdatei `event-keywords.lock`).
//! * Abschaltbar in fotoLib (`event_keywords = false` in `fotorating.toml`, [`enabled`]).
//!
//! Videos bleiben außen vor (ihre Stichwörter stehen nicht im Index), ebenso ausgeblendete Ordner im
//! Hintergrundlauf (evtl. nicht angesteckt).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

use crate::library::Library;
use crate::xmp::Extra;

/// Dateiarten, deren Stichwörter im Index stehen (wie [`crate::keywords::index_all`]).
pub(crate) const KINDS: &str = "'raw','jpeg','heif','png'";

/// Einstellung „Ereignis als Stichwort“ aus fotoLib (`event_keywords` in `fotorating.toml`,
/// Standard an).
pub fn enabled() -> bool {
    std::fs::read_to_string(crate::paths::app_dir().join("fotorating.toml"))
        .map(|s| !s.lines().any(|l| l.split('#').next().unwrap_or("").replace(' ', "") == "event_keywords=false"))
        .unwrap_or(true)
}

/// Ereignis eines Ordners: der nächstgelegene Pfadteil mit Ereignis ([`crate::stats::event_of`]).
pub fn event_for(folder: &str) -> Option<String> {
    let mut cur = folder.trim_end_matches(['\\', '/']);
    while !cur.is_empty() {
        if let Some(e) = crate::stats::event_of(cur) {
            return Some(e);
        }
        match cur.rfind(['\\', '/']) {
            Some(i) => cur = &cur[..i],
            None => break,
        }
    }
    None
}

/// Steht `event` schon in der Liste (bei Hierarchien das letzte Glied, ohne Groß-/Kleinschreibung)?
pub(crate) fn has_keyword(keywords: &[String], event: &str) -> bool {
    keywords.iter().any(|k| k.rsplit(['|', '/']).next().unwrap_or(k).trim().eq_ignore_ascii_case(event.trim()))
}

fn ensure_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS event_keywords (
            folder TEXT NOT NULL COLLATE NOCASE, stem TEXT NOT NULL COLLATE NOCASE, event TEXT NOT NULL,
            PRIMARY KEY (folder, stem))",
    )?;
    Ok(())
}

fn mark_done(conn: &Connection, folder: &str, stem: &str, event: &str) -> Result<()> {
    conn.prepare_cached("INSERT OR REPLACE INTO event_keywords (folder, stem, event) VALUES (?1, ?2, ?3)")?.execute(params![folder, stem, event])?;
    Ok(())
}

/// Ergänzt `event` als Stichwort einer Aufnahme (Sidecars, dann Index). `Ok(true)` = geschrieben,
/// `Ok(false)` = stand schon drin.
pub fn add_to_group(lib: &Library, folder: &Path, stem: &str, exts: &[String], event: &str) -> Result<bool> {
    let _guard = write_guard();
    let r = crate::keywords::read_group(folder, stem, exts).with_context(|| format!("{} lesen", folder.join(stem).display()))?;
    if has_keyword(&r.keywords, event) {
        return Ok(false);
    }
    write_ops(lib, folder, stem, exts, r, &[(event.to_string(), true)])?;
    Ok(true)
}

/// Lesen und Schreiben einer Sidecar gehören zusammen: Ereignis- und Look-Stichwörter laufen in
/// eigenen Threads und würden sich sonst gegenseitig überschreiben.
static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn write_guard() -> std::sync::MutexGuard<'static, ()> {
    WRITE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ändert Stichwörter einer Aufnahme (`true` = hinzufügen, `false` = entfernen) in den Sidecars
/// und führt den Index nach. `r` ist der eben gelesene Stand; Bewertung und alles Übrige
/// bleiben, Bilddateien werden nie verändert.
pub(crate) fn write_ops(lib: &Library, folder: &Path, stem: &str, exts: &[String], r: crate::keywords::Read, ops: &[(String, bool)]) -> Result<()> {
    let labels = r.labels.unwrap_or_default();
    let mut extra = Extra::default();
    // Ist eine Greycard-`.gcd` die neueste Quelle, deren Stichwörter mitnehmen: Danach ist die
    // XMP die neueste Quelle, und ohne sie gingen sie im Index verloren.
    if crate::rating::newest_source(folder, stem, exts).is_some_and(|(p, _)| crate::greycard::is_gcd(&p)) {
        extra.keywords.extend(r.keywords.iter().map(|k| (k.clone(), true)));
    }
    extra.keywords.extend(ops.iter().cloned());
    crate::rating::write_with(folder, stem, exts, &[], &labels, &extra, false, None)?;
    // Index wie beim Abgleich nachführen (mtime merken, damit nicht noch einmal gelesen wird)
    let r = crate::keywords::read_group(folder, stem, exts)?;
    let f = folder.to_string_lossy();
    if let Some(l) = &r.labels {
        crate::rating::store_with_color(&lib.conn, &f, stem, l, r.color, r.mtime)?;
    }
    crate::keywords::store(&lib.conn, &f, stem, &r.keywords, r.mtime)?;
    Ok(())
}

/// Steht das Stichwort laut Index schon an der Aufnahme?
fn indexed(conn: &Connection, folder: &str, stem: &str, event: &str) -> Result<bool> {
    let mut st = conn.prepare_cached("SELECT keyword FROM keywords WHERE folder = ?1 AND stem = ?2")?;
    let kws: Vec<String> = st.query_map(params![folder, stem], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(has_keyword(&kws, event))
}

/// Eine Aufnahme bearbeiten und als erledigt vermerken. `Ok(true)` = Sidecar geschrieben.
fn process(lib: &Library, folder: &str, stem: &str, exts: &[String], event: Option<&str>) -> Result<bool> {
    let written = match event {
        Some(e) if !indexed(&lib.conn, folder, stem, e)? => add_to_group(lib, Path::new(folder), stem, exts, e)?,
        _ => false,
    };
    mark_done(&lib.conn, folder, stem, event.unwrap_or(""))?;
    Ok(written)
}

pub(crate) fn split_exts(s: &str) -> Vec<String> {
    s.split('|').filter(|e| !e.is_empty()).map(str::to_string).collect()
}

/// Ergänzt das Ereignis-Stichwort für alle Aufnahmen in `folders` und ihren Unterordnern
/// (nach Import, Umsortieren, Umbenennen). Gibt die Zahl geschriebener Aufnahmen zurück;
/// Fehler einzelner Aufnahmen landen im Log.
pub fn apply_folders(lib: &Library, folders: &[PathBuf]) -> Result<usize> {
    ensure_table(&lib.conn)?;
    let mut written = 0;
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for dir in folders {
        let d = dir.to_string_lossy().trim_end_matches('\\').to_string();
        let like = format!("{}\\%", d.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
        let rows: Vec<(String, String, String)> = {
            let mut st = lib.conn.prepare(&format!(
                "SELECT folder, stem, group_concat(ext, '|') FROM files
                 WHERE kind IN ({KINDS}) AND (folder = ?1 COLLATE NOCASE OR folder LIKE ?2 ESCAPE '!')
                 GROUP BY folder, stem"
            ))?;
            let v = st.query_map(params![d, like], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            v
        };
        let mut events: HashMap<String, Option<String>> = HashMap::new();
        for (folder, stem, exts) in rows {
            if !seen.insert((folder.to_lowercase(), stem.to_lowercase())) {
                continue;
            }
            let event = events.entry(folder.clone()).or_insert_with(|| event_for(&folder)).clone();
            match process(lib, &folder, &stem, &split_exts(&exts), event.as_deref()) {
                Ok(true) => written += 1,
                Ok(false) => {}
                Err(e) => log::warn!("Ereignis-Stichwort {folder}\\{stem}: {e:#}"),
            }
        }
    }
    if written > 0 {
        log::info!("Ereignis-Stichwort an {written} Aufnahmen ergänzt");
    }
    Ok(written)
}

/// Wie [`apply_folders`], nur wenn eingeschaltet; Fehler nur ins Log (für Import und Umsortieren).
pub fn apply_folders_if_enabled(lib: &Library, folders: &[PathBuf]) {
    if !folders.is_empty() && enabled() && let Err(e) = apply_folders(lib, folders) {
        log::warn!("Ereignis-Stichwort: {e:#}");
    }
}

/// Noch nicht bearbeitete Aufnahmen in Ordnern mit Ereignis, deren Stichwort laut Index fehlt:
/// `(Aufnahmen, Ordner)`. Für Anzeige und Abschätzung; liest keine Datei.
pub fn pending(conn: &Connection, reveal: bool) -> Result<(usize, usize)> {
    ensure_table(conn)?;
    let mut st = conn.prepare(&format!(
        "SELECT f.folder, f.stem, (SELECT group_concat(k.keyword, '|') FROM keywords k WHERE k.folder = f.folder AND k.stem = f.stem)
         FROM files f WHERE f.kind IN ({KINDS}) AND {}
           AND NOT EXISTS (SELECT 1 FROM event_keywords d WHERE d.folder = f.folder AND d.stem = f.stem)
         GROUP BY f.folder, f.stem",
        crate::hidden::group_visible_sql("f", reveal)
    ))?;
    let mut rows = st.query([])?;
    let mut events: HashMap<String, Option<String>> = HashMap::new();
    let (mut groups, mut folders) = (0usize, HashSet::new());
    while let Some(r) = rows.next()? {
        let (folder, kws): (String, Option<String>) = (r.get(0)?, r.get(2)?);
        let Some(event) = events.entry(folder.clone()).or_insert_with(|| event_for(&folder)).clone() else { continue };
        if has_keyword(&split_exts(&kws.unwrap_or_default()), &event) {
            continue;
        }
        groups += 1;
        folders.insert(folder.to_lowercase());
    }
    Ok((groups, folders.len()))
}

/// Zustand des Hintergrundlaufs (über mehrere Schritte).
#[derive(Default)]
pub struct Runner {
    /// Ordner, die gerade nicht erreichbar sind oder Fehler lieferten (bis Programmende übergehen)
    skip_folders: HashSet<String>,
    cleaned: bool,
}

impl Runner {
    /// Bearbeitet höchstens `budget` Aufnahmen mit Ereignis (ohne Ereignis werden nur vermerkt).
    /// Gibt die Zahl bearbeiteter Aufnahmen zurück; 0 = nichts mehr zu tun.
    pub fn step(&mut self, lib: &Library, budget: usize, cancel: &AtomicBool) -> Result<usize> {
        ensure_table(&lib.conn)?;
        if !self.cleaned {
            // Einträge verschobener/entfernter Aufnahmen aufräumen
            lib.conn.execute(
                "DELETE FROM event_keywords WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.folder = event_keywords.folder AND f.stem = event_keywords.stem)",
                [],
            )?;
            self.cleaned = true;
        }
        // übergangene Ordner gar nicht erst abfragen (sonst blockieren sie das Abfragelimit)
        let skip: Vec<&String> = self.skip_folders.iter().collect();
        let not_in = if skip.is_empty() { String::new() } else { format!("AND f.folder NOT IN ({})", vec!["?"; skip.len()].join(",")) };
        let limit = (budget * 40).to_string();
        let rows: Vec<(String, String, String)> = {
            let mut st = lib.conn.prepare(&format!(
                "SELECT f.folder, f.stem, group_concat(f.ext, '|') FROM files f
                 WHERE f.kind IN ({KINDS}) AND {} {not_in}
                   AND NOT EXISTS (SELECT 1 FROM event_keywords d WHERE d.folder = f.folder AND d.stem = f.stem)
                 GROUP BY f.folder, f.stem LIMIT {limit}",
                crate::hidden::group_visible_sql("f", false)
            ))?;
            let v = st.query_map(rusqlite::params_from_iter(skip), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            v
        };
        let mut events: HashMap<String, Option<String>> = HashMap::new();
        let mut reachable: HashMap<String, bool> = HashMap::new();
        let (mut work, mut handled) = (0usize, 0usize);
        // Aufnahmen ohne Ereignis gesammelt vermerken (keine Datei wird gelesen)
        lib.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            for (folder, stem, _) in &rows {
                if events.entry(folder.clone()).or_insert_with(|| event_for(folder)).is_none() {
                    mark_done(&lib.conn, folder, stem, "")?;
                    handled += 1;
                }
            }
            Ok(())
        })();
        match res {
            Ok(()) => lib.conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = lib.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        for (folder, stem, exts) in rows {
            if work >= budget || cancel.load(Ordering::Relaxed) {
                break;
            }
            let Some(event) = events.get(&folder).cloned().flatten() else { continue };
            if self.skip_folders.contains(&folder) {
                continue;
            }
            if !*reachable.entry(folder.clone()).or_insert_with(|| Path::new(&folder).is_dir()) {
                self.skip_folders.insert(folder);
                continue;
            }
            match process(lib, &folder, &stem, &split_exts(&exts), Some(&event)) {
                Ok(_) => {}
                Err(e) => {
                    log::warn!("Ereignis-Stichwort {folder}\\{stem}: {e:#} – Ordner wird vorerst übergangen");
                    self.skip_folders.insert(folder);
                }
            }
            work += 1;
        }
        Ok(work + handled)
    }
}

/// Startet den Hintergrundlauf für den Bestand auf einem Thread mit Hintergrund-Priorität.
/// `pause()` = gerade nicht arbeiten (Sync, Backup). `hold_lock`: die Sperrdatei bis
/// Programmende behalten (fotoSync, das weiß, wann es synchronisiert); sonst nur je Schritt
/// (fotoLib arbeitet so nur, solange fotoSync nicht läuft).
pub fn spawn_background(pause: impl Fn() -> bool + Send + 'static, hold_lock: bool) {
    let _ = std::thread::Builder::new().name("event-keywords".into()).spawn(move || {
        crate::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(std::time::Duration::from_secs(20));
        let mut held: Option<std::fs::File> = None;
        let mut lib: Option<Library> = None;
        let mut runner = Runner::default();
        let cancel = AtomicBool::new(false);
        let (mut total, mut started) = (0usize, std::time::Instant::now());
        loop {
            let mut wait = std::time::Duration::from_secs(60);
            if enabled() && !pause() {
                let mut lock = if held.is_some() { None } else { crate::os::try_lock_file("event-keywords.lock") };
                if hold_lock && lock.is_some() {
                    held = lock.take();
                }
                let have = held.is_some() || lock.is_some();
                if have && lib.is_none() {
                    lib = Library::open_default().map_err(|e| log::warn!("Ereignis-Stichwörter: Library: {e:#}")).ok();
                }
                if have && let Some(l) = &lib {
                    match runner.step(l, 25, &cancel) {
                        Ok(0) => {
                            if total > 0 {
                                log::info!("Ereignis-Stichwörter: {total} Aufnahmen in {:.0} s geprüft", started.elapsed().as_secs_f32());
                                total = 0;
                            }
                        }
                        Ok(n) => {
                            if total == 0 {
                                started = std::time::Instant::now();
                            }
                            total += n;
                            wait = std::time::Duration::from_millis(300);
                        }
                        Err(e) => log::warn!("Ereignis-Stichwörter: {e:#}"),
                    }
                }
                drop(lock);
            }
            std::thread::sleep(wait);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Meta;
    use crate::xmp::{Labels, Pick};

    #[test]
    fn event_from_path_and_subfolders() {
        assert_eq!(event_for(r"D:\F\2013\20130828_Hamburg").as_deref(), Some("Hamburg"));
        assert_eq!(event_for(r"D:\F\2013\20130828_Hamburg\auswahl").as_deref(), Some("Hamburg"));
        assert_eq!(event_for(r"D:\F\20130828_Hamburg\20130829_Lübeck").as_deref(), Some("Lübeck"));
        assert_eq!(event_for(r"D:\F\20130828_Hamburg\20130829").as_deref(), Some("Hamburg"));
        assert_eq!(event_for(r"D:\F\2013\20130828"), None);
        assert_eq!(event_for(r"D:\F\Grafik"), None);
        assert!(has_keyword(&["Orte|Hamburg".into()], "hamburg"));
        assert!(!has_keyword(&["Hamburger".into()], "Hamburg"));
    }

    fn setup(name: &str) -> (PathBuf, Library) {
        let dir = std::env::temp_dir().join(format!("fotocore-evkw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir, Library::open(Path::new(":memory:")).unwrap())
    }

    fn add(lib: &Library, dir: &Path, names: &[&str]) {
        std::fs::create_dir_all(dir).unwrap();
        for n in names {
            std::fs::write(dir.join(n), b"x").unwrap();
            lib.upsert_file(&dir.join(n), &Meta::default(), n, None).unwrap();
        }
    }

    #[test]
    fn adds_keyword_keeps_labels_and_others() {
        let (root, lib) = setup("add");
        let ev = root.join("20130828_Hamburg");
        let sub = ev.join("auswahl");
        let plain = root.join("20130829");
        add(&lib, &ev, &["A.RAF", "A.JPG", "B.JPG", "V.MP4"]);
        add(&lib, &sub, &["C.JPG"]);
        add(&lib, &plain, &["D.JPG"]);
        // A hat schon eine Sidecar mit Bewertung und Stichwörtern (Lightroom-Hierarchie)
        let xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:lr="http://ns.adobe.com/lightroom/1.0/" xmp:Rating="4" xmp:Label="Green">
<dc:subject><rdf:Bag><rdf:li>Erika</rdf:li></rdf:Bag></dc:subject>
<lr:hierarchicalSubject><rdf:Bag><rdf:li>Personen|Erika</rdf:li></rdf:Bag></lr:hierarchicalSubject>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(ev.join("A.xmp"), xml).unwrap();
        // B trägt das Stichwort schon (andere Schreibweise): bleibt unberührt
        crate::rating::write_with(&ev, "B", &["JPG".into()], &[], &Labels::default(), &Extra::keyword("hamburg", true), false, None).unwrap();
        let b_before = std::fs::read(ev.join("B.xmp")).unwrap();

        let cancel = AtomicBool::new(false);
        let mut runner = Runner::default();
        assert_eq!(pending(&lib.conn, false).unwrap(), (3, 2), "A, B (Index kennt es noch nicht), C");
        while runner.step(&lib, 2, &cancel).unwrap() > 0 {}
        assert_eq!(pending(&lib.conn, false).unwrap(), (0, 0));

        let a = std::fs::read_to_string(ev.join("A.xmp")).unwrap();
        let (l, color, kws) = crate::xmp::read_all(&a).unwrap();
        assert_eq!((l.rating, l.pick), (4, Pick::None));
        assert_eq!(color, crate::xmp::ColorLabel::Green);
        assert_eq!(kws, ["Erika", "Hamburg"]);
        assert_eq!(a.matches(">Hamburg<").count(), 2, "dc:subject und lr:hierarchicalSubject: {a}");
        assert_eq!(std::fs::read(ev.join("B.xmp")).unwrap(), b_before);
        // Unterordner zählt zum Ereignis, Ordner ohne Ereignis und Videos nicht
        assert!(crate::xmp::read_keywords(&std::fs::read_to_string(sub.join("C.xmp")).unwrap()).unwrap() == ["Hamburg"]);
        assert!(!plain.join("D.xmp").exists());
        assert!(!ev.join("V.xmp").exists());
        // Index nachgeführt
        let f = ev.to_string_lossy();
        assert_eq!(crate::keywords::of_group(&lib.conn, &f, "A").unwrap(), ["Erika", "Hamburg"]);

        // Stichwort von Hand entfernt: kommt nicht wieder
        crate::rating::write_with(&sub, "C", &["JPG".into()], &[], &Labels::default(), &Extra::keyword("Hamburg", false), false, Some(&lib)).unwrap();
        let mut runner = Runner::default();
        assert_eq!(runner.step(&lib, 10, &cancel).unwrap(), 0);
        assert!(crate::xmp::read_keywords(&std::fs::read_to_string(sub.join("C.xmp")).unwrap()).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_after_move_and_greycard_keywords_survive() {
        let (root, lib) = setup("apply");
        let ev = root.join("2024-06-22 Urlaub_Kroatien");
        add(&lib, &ev, &["A.RAF", "E.RAF"]);
        // E: nur Greycard-.gcd mit Stichwort und Bewertung
        std::fs::write(ev.join("E.RAF.gcd"), r#"{"meta":{"rating":3,"flag":"pick","keywords":["Meer"]}}"#).unwrap();
        assert_eq!(apply_folders(&lib, std::slice::from_ref(&root)).unwrap(), 2);
        let f = ev.to_string_lossy();
        assert_eq!(crate::keywords::of_group(&lib.conn, &f, "A").unwrap(), ["Urlaub Kroatien"]);
        assert_eq!(crate::keywords::of_group(&lib.conn, &f, "E").unwrap(), ["Meer", "Urlaub Kroatien"]);
        let l = crate::rating::read(&ev, "E", &["RAF".into()]).unwrap();
        assert_eq!((l.rating, l.pick), (3, Pick::Accepted));
        // zweiter Lauf: nichts mehr zu schreiben
        assert_eq!(apply_folders(&lib, std::slice::from_ref(&ev)).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
