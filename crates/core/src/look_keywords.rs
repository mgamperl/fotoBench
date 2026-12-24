//! Fuji-Look als Stichwort: Aufnahmen, deren Look in der Sammlung einen Namen hat
//! ([`crate::fuji_look`]), bekommen `fuji_<name>` („Sommer Tag“ → `fuji_sommer_tag`).
//!
//! * Nur genau erkannte Looks (gleiche Einstellungen wie ein benanntes Profil). Bei RAW + JPG
//!   zählt der Look des RAW, wie in der Info-Spalte.
//! * Geschrieben wird in die XMP-Sidecars wie beim Ereignis-Stichwort
//!   ([`crate::event_keywords::write_ops`]); Bilddateien werden nie verändert.
//! * Die Tabelle `look_keywords` merkt sich je Aufnahme den zuletzt bearbeiteten Look-Namen, das
//!   Stichwort und ob es von hier stammt (`auto`). Nur solche werden beim Umbenennen eines
//!   Looks ersetzt. Stand das Stichwort schon vorher da, gilt es als eigenes und bleibt.
//!   Geht die Tabelle verloren (Library neu aufgebaut), gelten alle als eigene: Dann kommt beim
//!   Umbenennen das neue dazu, das alte bleibt stehen.
//! * Von Hand entfernte Stichwörter kommen nicht wieder, auch nicht nach dem Umbenennen.
//! * Verliert ein Look seinen Namen, bleibt das Stichwort. Eine fehlende `looks.json` darf nicht
//!   Tausende Sidecars ändern.
//! * Standard **aus** (`look_keywords` in `fotorating.toml`): fotoLib zeigt vor dem Einschalten,
//!   wie viele Aufnahmen betroffen sind ([`preview`]). Danach läuft alles im Hintergrund
//!   ([`spawn_background`]): Bestand, neu eingelesene Fotos, neu benannte und umbenannte Looks.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use anyhow::Result;
use rusqlite::{Connection, params};

use crate::event_keywords::{KINDS, has_keyword, split_exts, write_ops};
use crate::fuji_look::{self, Collection};
use crate::library::Library;

const PREFIX: &str = "fuji_";

/// Einstellung „Fuji-Look als Stichwort“ aus fotoLib (Standard aus).
pub fn enabled() -> bool {
    std::fs::read_to_string(crate::paths::app_dir().join("fotorating.toml")).is_ok_and(|s| enabled_in(&s))
}

fn enabled_in(toml: &str) -> bool {
    toml.lines().any(|l| l.split('#').next().unwrap_or("").replace(' ', "") == "look_keywords=true")
}

/// Stichwort zu einem Look-Namen: klein, Leerzeichen und Sonderzeichen werden zu `_` (Komma,
/// `|` und `/` trennen in anderen Programmen Stichwörter oder Ebenen), Apostrophe fallen weg,
/// Umlaute bleiben. `None`, wenn nichts übrig bleibt.
pub fn keyword_for(name: &str) -> Option<String> {
    let mut out = String::new();
    for c in name.to_lowercase().chars().filter(|c| !matches!(c, '\'' | '’' | '‘' | '`' | '´')) {
        if c.is_alphanumeric() || matches!(c, '-' | '+' | '.') {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_');
    out.chars().any(char::is_alphanumeric).then(|| format!("{PREFIX}{out}"))
}

pub(crate) fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS look_keywords (
            folder TEXT NOT NULL COLLATE NOCASE, stem TEXT NOT NULL COLLATE NOCASE,
            name TEXT NOT NULL,      -- zuletzt bearbeiteter Look-Name
            keyword TEXT NOT NULL,   -- Stichwort dazu
            auto INTEGER NOT NULL,   -- 1 = von hier gesetzt
            PRIMARY KEY (folder, stem))",
    )
}

/// Eine Aufnahme, deren Look-Name noch nicht (oder anders) bearbeitet ist.
struct Todo {
    folder: String,
    stem: String,
    exts: Vec<String>,
    name: String,
    /// Bisheriges Stichwort und ob es von hier stammt
    old: Option<(String, bool)>,
}

fn todo(conn: &Connection, reveal: bool, limit: usize) -> Result<Vec<Todo>> {
    let mut st = conn.prepare(&format!(
        "WITH g AS (SELECT DISTINCT x.folder, x.stem FROM look_names n JOIN exif_values e ON e.look = n.look JOIN files x ON x.path = e.path)
         SELECT * FROM (
           SELECT g.folder AS folder, g.stem AS stem,
             (SELECT group_concat(f.ext, '|') FROM files f WHERE f.folder = g.folder AND f.stem = g.stem AND f.kind IN ({KINDS})) AS exts,
             (SELECT n.name FROM files x JOIN exif_values e ON e.path = x.path LEFT JOIN look_names n ON n.look = e.look
              WHERE x.folder = g.folder AND x.stem = g.stem AND e.look <> '' ORDER BY x.kind DESC LIMIT 1) AS name,
             d.name AS done, d.keyword, d.auto
           FROM g LEFT JOIN look_keywords d ON d.folder = g.folder AND d.stem = g.stem) v
         WHERE name IS NOT NULL AND exts IS NOT NULL AND done IS NOT name AND {} LIMIT ?1",
        crate::hidden::group_visible_sql("v", reveal)
    ))?;
    let rows = st.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
        let old: Option<String> = r.get(5)?;
        let auto: Option<bool> = r.get(6)?;
        Ok(Todo { folder: r.get(0)?, stem: r.get(1)?, exts: split_exts(&r.get::<_, String>(2)?), name: r.get(3)?, old: old.filter(|k| !k.is_empty()).map(|k| (k, auto.unwrap_or(false))) })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Was das Einschalten schreiben würde (nur nach dem Index, liest keine Datei).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub photos: usize,
    /// Bilddateien dieser Aufnahmen (RAW und JPG einzeln)
    pub files: usize,
    /// Stichwort und Zahl der Aufnahmen, häufigste zuerst
    pub keywords: Vec<(String, usize)>,
}

pub fn preview(conn: &Connection) -> Result<Preview> {
    let mut p = Preview::default();
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for t in todo(conn, false, usize::MAX)? {
        let Some(k) = keyword_for(&t.name) else { continue };
        if t.old.as_ref().is_some_and(|o| o.0 == k) || has_keyword(&crate::keywords::of_group_with(conn, &t.folder, &t.stem, true)?, &k) {
            continue;
        }
        p.photos += 1;
        p.files += t.exts.len();
        *by.entry(k).or_default() += 1;
    }
    p.keywords = by.into_iter().collect();
    p.keywords.sort_by_key(|k| std::cmp::Reverse(k.1));
    Ok(p)
}

/// Bearbeitet eine Aufnahme und vermerkt sie. `Ok(true)` = Sidecar geschrieben.
fn process(lib: &Library, t: &Todo) -> Result<bool> {
    let new = keyword_for(&t.name);
    let mut ops: Vec<(String, bool)> = Vec::new();
    let mut auto = false;
    if let Some(new) = &new {
        let _guard = crate::event_keywords::write_guard();
        let read = crate::keywords::read_group(Path::new(&t.folder), &t.stem, &t.exts)?;
        let there = has_keyword(&read.keywords, new);
        match &t.old {
            // Nur anders geschriebener Name, gleiches Stichwort
            Some((old, was)) if old == new => auto = *was,
            // Von Hand entfernt: nicht wiederbringen
            Some((old, _)) if !has_keyword(&read.keywords, old) => {}
            old => {
                if let Some((old, true)) = old {
                    ops.push((old.clone(), false));
                }
                if !there {
                    ops.push((new.clone(), true));
                    auto = true;
                }
            }
        }
        if !ops.is_empty() {
            write_ops(lib, Path::new(&t.folder), &t.stem, &t.exts, read, &ops)?;
        }
    }
    lib.conn
        .prepare_cached("INSERT OR REPLACE INTO look_keywords (folder, stem, name, keyword, auto) VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![t.folder, t.stem, t.name, new.unwrap_or_default(), auto])?;
    Ok(!ops.is_empty())
}

/// Zustand des Hintergrundlaufs (über mehrere Schritte).
#[derive(Default)]
pub struct Runner {
    queue: VecDeque<Todo>,
    /// Ordner, die gerade nicht erreichbar sind oder Fehler lieferten (bis Programmende übergehen)
    skip_folders: HashSet<String>,
    /// Aufnahmen, deren Dateien fehlen (Library noch nicht abgeglichen)
    skip_groups: HashSet<(String, String)>,
    names_at: Option<Option<SystemTime>>,
}

impl Runner {
    /// Look-Namen übernehmen, wenn sich die Sammlung geändert hat (fujiSims kann ohne fotoLib laufen).
    fn refresh_names(&mut self, lib: &Library) -> Result<()> {
        let mtime = std::fs::metadata(fuji_look::collection_path()).and_then(|m| m.modified()).ok();
        if self.names_at != Some(mtime) {
            fuji_look::sync_names(&lib.conn, &Collection::load()?)?;
            self.names_at = Some(mtime);
            self.queue.clear();
        }
        Ok(())
    }

    /// Bearbeitet höchstens `budget` Aufnahmen: (bearbeitet, davon Sidecars geschrieben).
    /// 0 bearbeitet = nichts mehr zu tun.
    pub fn step(&mut self, lib: &Library, budget: usize, cancel: &AtomicBool) -> Result<(usize, usize)> {
        if self.queue.is_empty() {
            let skip = |t: &Todo| self.skip_folders.contains(&t.folder) || self.skip_groups.contains(&(t.folder.clone(), t.stem.clone()));
            self.queue = todo(&lib.conn, false, usize::MAX)?.into_iter().filter(|t| !skip(t)).collect();
        }
        let (mut done, mut written) = (0, 0);
        while done < budget && !cancel.load(Ordering::Relaxed) {
            let Some(t) = self.queue.pop_front() else { break };
            if self.skip_folders.contains(&t.folder) {
                continue;
            }
            done += 1;
            let dir = Path::new(&t.folder);
            if !dir.is_dir() {
                self.skip_folders.insert(t.folder);
                continue;
            }
            // Inzwischen verschoben oder gelöscht: keine verwaiste Sidecar anlegen
            if !t.exts.iter().any(|e| dir.join(format!("{}.{e}", t.stem)).is_file()) {
                self.skip_groups.insert((t.folder, t.stem));
                continue;
            }
            match process(lib, &t) {
                Ok(w) => written += usize::from(w),
                Err(e) => {
                    log::warn!("Look-Stichwort {}\\{}: {e:#} – Ordner wird vorerst übergangen", t.folder, t.stem);
                    self.skip_folders.insert(t.folder);
                }
            }
        }
        Ok((done, written))
    }
}

/// Startet den Hintergrundlauf (Parameter wie [`crate::event_keywords::spawn_background`]).
/// Hat eine eigene Sperrdatei; im selben Programm schützt [`crate::event_keywords::write_guard`].
pub fn spawn_background(pause: impl Fn() -> bool + Send + 'static, hold_lock: bool) {
    let _ = std::thread::Builder::new().name("look-keywords".into()).spawn(move || {
        crate::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(std::time::Duration::from_secs(30));
        let mut held: Option<std::fs::File> = None;
        let mut lib: Option<Library> = None;
        let mut runner = Runner::default();
        let cancel = AtomicBool::new(false);
        let mut total = 0usize;
        loop {
            let mut wait = std::time::Duration::from_secs(30);
            if !enabled() {
                runner.queue.clear();
            } else if !pause() {
                let mut lock = if held.is_some() { None } else { crate::os::try_lock_file("look-keywords.lock") };
                if hold_lock && lock.is_some() {
                    held = lock.take();
                }
                let have = held.is_some() || lock.is_some();
                if have && lib.is_none() {
                    lib = Library::open_default().map_err(|e| log::warn!("Look-Stichwörter: Library: {e:#}")).ok();
                }
                if have && let Some(l) = &lib {
                    match runner.refresh_names(l).and_then(|()| runner.step(l, 25, &cancel)) {
                        Ok((0, _)) => {
                            if total > 0 {
                                log::info!("Look-Stichwörter: {total} Aufnahmen geändert");
                                total = 0;
                            }
                        }
                        Ok((_, n)) => {
                            total += n;
                            wait = std::time::Duration::from_millis(300);
                        }
                        Err(e) => log::warn!("Look-Stichwörter: {e:#}"),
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
    use crate::exif_values::{self, Values};
    use crate::fuji_look::Recipe;
    use crate::xmp::{Extra, Labels, Pick};
    use std::path::PathBuf;

    #[test]
    fn keyword_from_name() {
        let k = |n: &str| keyword_for(n);
        assert_eq!(k("Sommer").as_deref(), Some("fuji_sommer"));
        assert_eq!(k("  Sommer  TAG ").as_deref(), Some("fuji_sommer_tag"));
        assert_eq!(k("Straße Grün").as_deref(), Some("fuji_straße_grün"));
        assert_eq!(k("Otto's Portra 400").as_deref(), Some("fuji_ottos_portra_400"));
        assert_eq!(k("C1 – Nacht/Stadt, v1.2 (neu)").as_deref(), Some("fuji_c1_nacht_stadt_v1.2_neu"));
        assert_eq!(k("A|B").as_deref(), Some("fuji_a_b"));
        assert_eq!(k("…"), None);
        assert_eq!(k(""), None);
        assert!(!enabled_in("event_keywords = true"));
        assert!(!enabled_in("look_keywords = false"));
        assert!(enabled_in("a = 1\nlook_keywords = true\n"));
    }

    fn look(film: u16) -> Recipe {
        Recipe { film, color: 20, ..Recipe::default() }
    }

    fn setup(name: &str) -> (PathBuf, Library) {
        let dir = std::env::temp_dir().join(format!("fotocore-lookkw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir, Library::open(Path::new(":memory:")).unwrap())
    }

    fn add(lib: &Library, dir: &Path, file: &str, look: Option<Recipe>) {
        let p = dir.join(file);
        std::fs::write(&p, format!("Bild {file}")).unwrap();
        lib.upsert_file(&p, &crate::meta::Meta::default(), file, None).unwrap();
        exif_values::store(&lib.conn, &p.to_string_lossy(), 1, &Values { camera: "FUJIFILM X-T5".into(), look, ..Values::default() }).unwrap();
    }

    fn names(lib: &Library, looks: &[(u16, &str)]) {
        let mut c = Collection::default();
        for (film, n) in looks {
            c.name_look(&look(*film), n);
        }
        fuji_look::sync_names(&lib.conn, &c).unwrap();
    }

    fn run(lib: &Library) -> usize {
        let (mut r, cancel, mut written) = (Runner::default(), AtomicBool::new(false), 0);
        loop {
            match r.step(lib, 2, &cancel).unwrap() {
                (0, _) => return written,
                (_, n) => written += n,
            }
        }
    }

    fn sidecar(dir: &Path, stem: &str) -> Vec<String> {
        std::fs::read_to_string(dir.join(format!("{stem}.xmp"))).map(|t| crate::xmp::read_keywords(&t).unwrap()).unwrap_or_default()
    }

    fn own(lib: &Library, dir: &Path, stem: &str, k: &str, add: bool) {
        let l = crate::rating::read(dir, stem, &["JPG".into()]).unwrap_or_default();
        crate::rating::write_with(dir, stem, &["JPG".into()], &[], &l, &Extra::keyword(k, add), false, Some(lib)).unwrap();
    }

    #[test]
    fn writes_only_named_looks_into_sidecars() {
        let (dir, lib) = setup("write");
        add(&lib, &dir, "A.RAF", Some(look(0x0B)));
        add(&lib, &dir, "A.JPG", Some(look(0x0B)));
        add(&lib, &dir, "B.JPG", Some(look(0x11)));
        add(&lib, &dir, "C.JPG", None);
        // RAW ohne Namen, JPG mit: Es zählt das RAW, wie in der Info-Spalte
        add(&lib, &dir, "D.RAF", Some(look(0x11)));
        add(&lib, &dir, "D.JPG", Some(look(0x0B)));
        let l = Labels { rating: 4, pick: Pick::Accepted, ..Labels::default() };
        crate::rating::write_with(&dir, "A", &["RAF".into(), "JPG".into()], &[], &l, &Extra::keyword("Urlaub", true), false, Some(&lib)).unwrap();
        assert_eq!(preview(&lib.conn).unwrap(), Preview::default());
        names(&lib, &[(0x0B, "Sommer Tag")]);
        assert_eq!(preview(&lib.conn).unwrap(), Preview { photos: 1, files: 2, keywords: vec![("fuji_sommer_tag".into(), 1)] });
        assert_eq!(run(&lib), 1);
        assert_eq!(sidecar(&dir, "A"), ["Urlaub", "fuji_sommer_tag"]);
        assert_eq!(crate::rating::read(&dir, "A", &["RAF".into(), "JPG".into()]), Some(l), "Bewertung bleibt");
        assert_eq!(crate::keywords::of_group(&lib.conn, &dir.to_string_lossy(), "A").unwrap(), ["Urlaub", "fuji_sommer_tag"], "filterbar");
        for s in ["B", "C", "D"] {
            assert!(!dir.join(format!("{s}.xmp")).exists(), "{s}");
        }
        for f in ["A.RAF", "A.JPG", "B.JPG", "C.JPG", "D.RAF", "D.JPG"] {
            assert_eq!(std::fs::read(dir.join(f)).unwrap(), format!("Bild {f}").as_bytes(), "Bilddatei unverändert");
        }
        assert_eq!((run(&lib), preview(&lib.conn).unwrap().photos), (0, 0));
        // Neu eingelesenes Foto und neu benannter Look
        add(&lib, &dir, "E.JPG", Some(look(0x0B)));
        names(&lib, &[(0x0B, "Sommer Tag"), (0x11, "Abend")]);
        assert_eq!(run(&lib), 3);
        assert_eq!((sidecar(&dir, "E"), sidecar(&dir, "D")), (vec!["fuji_sommer_tag".to_string()], vec!["fuji_abend".to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_replaces_only_own_marks() {
        let (dir, lib) = setup("rename");
        for f in ["A.JPG", "B.JPG", "C.JPG", "D.JPG"] {
            add(&lib, &dir, f, Some(look(0x0B)));
        }
        own(&lib, &dir, "A", "fuji_eigenes", true);
        own(&lib, &dir, "B", "fuji_sommer", true); // selbst vergeben, bevor der Look so hieß
        names(&lib, &[(0x0B, "Sommer")]);
        assert_eq!(run(&lib), 3);
        own(&lib, &dir, "C", "fuji_sommer", false); // von Hand entfernt
        // Gleiches Stichwort, anders geschriebener Name: nichts zu schreiben
        names(&lib, &[(0x0B, "SOMMER")]);
        assert_eq!(run(&lib), 0);
        // Kein Name mehr (Sammlung fehlt): nichts anfassen
        names(&lib, &[]);
        assert_eq!(run(&lib), 0);
        names(&lib, &[(0x0B, "Herbst")]);
        assert_eq!(preview(&lib.conn).unwrap().photos, 4);
        assert_eq!(run(&lib), 3);
        assert_eq!(sidecar(&dir, "A"), ["fuji_eigenes", "fuji_herbst"]);
        assert_eq!(sidecar(&dir, "B"), ["fuji_sommer", "fuji_herbst"], "eigenes bleibt");
        assert!(sidecar(&dir, "C").is_empty(), "von Hand entfernt kommt nicht wieder");
        assert_eq!(sidecar(&dir, "D"), ["fuji_herbst"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nach dem Verschieben (Aufnahme, Ordner) weiß die Library noch, dass das Stichwort von hier ist.
    #[test]
    fn marks_follow_moves() {
        let (dir, lib) = setup("move");
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
        }
        add(&lib, &a, "A.JPG", Some(look(0x0B)));
        names(&lib, &[(0x0B, "Sommer")]);
        assert_eq!(run(&lib), 1);
        let (old, new) = (a.join("A.JPG"), b.join("X.JPG"));
        std::fs::rename(&old, &new).unwrap();
        std::fs::rename(a.join("A.xmp"), b.join("X.xmp")).unwrap();
        crate::resort::library_move_group(&lib, &[(old, new.clone())], &a, "A", &b, "X").unwrap();
        exif_values::store(&lib.conn, &new.to_string_lossy(), 1, &Values { look: Some(look(0x0B)), ..Values::default() }).unwrap();
        std::fs::rename(&b, &c).unwrap();
        lib.move_folder(&b, &c).unwrap();
        names(&lib, &[(0x0B, "Herbst")]);
        assert_eq!(run(&lib), 1);
        assert_eq!(sidecar(&c, "X"), ["fuji_herbst"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
