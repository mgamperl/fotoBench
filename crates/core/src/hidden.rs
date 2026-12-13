//! Ausgeblendete Ordner, Alben und Personen.
//!
//! Die Library kann Ordner, Alben und Personen als ausgeblendet markieren (Tabelle
//! `secret_folders`, Spalten `albums.secret` und `persons.secret`). Für sie gilt:
//! * **Ordner** (samt Unterordnern) und **statische Alben**: ihre Aufnahmen erscheinen
//!   nirgends, werden nicht eingelesen und nicht auf Gesichter untersucht. Fehlt ein solcher
//!   Ordner (Platte nicht angesteckt), gibt es keine Meldung.
//! * **Dynamische Alben** fehlen in der Albenliste.
//! * **Personen** erscheinen nicht in Listen und werden nicht vorgeschlagen. Ihre Fotos
//!   bleiben überall sichtbar; ihr Gesicht ist darauf nur als erkanntes Gesicht ohne Namen
//!   markiert (siehe `faces::faces_of_group`).
//! * Das **Backup** (fotoSync) überspringt ausgeblendete Ordner und Aufnahmen ausgeblendeter
//!   statischer Alben immer. Die mitgesicherte Library-Datenbank wird vorher von allen
//!   ausgeblendeten Einträgen bereinigt (`library_backup::strip_hidden`).
//! * **MCP-Server** sehen ausgeblendete Inhalte nie.
//!
//! [`revealed`] sagt, ob dieser Prozess ausgeblendete Inhalte ausnahmsweise mit anzeigt
//! (standardmäßig nicht).

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use rusqlite::Connection;

/// Ausgeblendete Inhalte in diesem Prozess mit anzeigen (nie gespeichert).
pub(crate) static REVEAL: AtomicBool = AtomicBool::new(false);

/// Zeigt dieser Prozess ausgeblendete Inhalte mit an?
pub fn revealed() -> bool {
    REVEAL.load(Ordering::SeqCst)
}

/// SQL: Die Aufnahme `{a}.folder`/`{a}.stem` liegt in einem ausgeblendeten Ordner oder einem
/// ausgeblendeten statischen Album.
pub fn group_hidden_sql(a: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM secret_folders sf
                  WHERE lower({a}.folder) = lower(sf.path)
                     OR lower(substr({a}.folder, 1, length(sf.path) + 1)) = lower(sf.path || '\\'))
          OR EXISTS (SELECT 1 FROM albums sa JOIN album_items si
                       ON si.album_id = sa.id AND si.folder = {a}.folder AND si.stem = {a}.stem
                     WHERE sa.secret = 1))"
    )
}

/// Bedingung „Aufnahme sichtbar“ (nicht in ausgeblendetem Ordner/Album); `reveal` =
/// ausgeblendete mit anzeigen.
pub fn group_visible_sql(a: &str, reveal: bool) -> String {
    if reveal { "1".into() } else { format!("NOT {}", group_hidden_sql(a)) }
}

/// Wie [`group_visible_sql`], mit [`revealed`] dieses Prozesses.
pub fn visible_sql(a: &str) -> String {
    group_visible_sql(a, revealed())
}

/// Bedingung „Person sichtbar“ für die Personen-Tabelle mit Alias `p`.
pub fn person_visible_sql(p: &str, reveal: bool) -> String {
    if reveal { "1".into() } else { format!("{p}.secret = 0") }
}

/// Wie [`person_visible_sql`], mit [`revealed`] dieses Prozesses.
pub fn person_visible(p: &str) -> String {
    person_visible_sql(p, revealed())
}

/// Bedingung „Stichwort sichtbar“ für die Stichwort-Tabelle mit Alias `{k}` (Spalten
/// folder, stem, keyword): Namen ausgeblendeter Personen stehen als Stichwort in den
/// Sidecars und werden nicht gezeigt – außer eine sichtbare Person gleichen Namens ist auf
/// der Aufnahme bestätigt.
pub fn keyword_visible_sql(k: &str, reveal: bool) -> String {
    if reveal {
        "1".into()
    } else {
        // CASE statt OR: die (teurere) Gesichter-Abfrage nur für Namen ausgeblendeter Personen;
        // `+kf.state`, damit SQLite über den Index (folder, stem) sucht statt über `state`
        format!(
            "(CASE WHEN NOT EXISTS (SELECT 1 FROM persons sk WHERE sk.secret = 1 AND sk.name = {k}.keyword COLLATE NOCASE) THEN 1
              ELSE EXISTS (SELECT 1 FROM faces kf JOIN persons kp ON kp.id = kf.person_id
                           WHERE kf.folder = {k}.folder AND kf.stem = {k}.stem AND +kf.state = 'confirmed'
                             AND kp.secret = 0 AND kp.name = {k}.keyword COLLATE NOCASE) END)"
        )
    }
}

/// Wie [`keyword_visible_sql`], mit [`revealed`] dieses Prozesses.
pub fn keyword_visible(k: &str) -> String {
    keyword_visible_sql(k, revealed())
}

/// Ordnerpfad als Schlüssel: native Trenner, ohne abschließenden Trenner.
pub(crate) fn folder_key(p: &str) -> String {
    let s = crate::os::native_seps(p);
    let t = s.trim_end_matches(crate::os::SEP);
    // Laufwerk allein („D:\“) bleibt „D:“, Unterordner beginnen dann mit „D:\“
    t.to_string()
}

/// Ausgeblendete Ordner (wie gespeichert).
pub fn folders(conn: &Connection) -> Result<Vec<String>> {
    let mut st = conn.prepare("SELECT path FROM secret_folders ORDER BY path COLLATE NOCASE")?;
    let rows = st.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ausgeblendete Ordner und Aufnahmen ausgeblendeter statischer Alben, für Prüfungen ohne
/// SQL (Ordner durchlaufen, Backup).
#[derive(Debug, Clone, Default)]
pub struct Hidden {
    /// Ordner in Kleinbuchstaben, ohne abschließenden Trenner
    folders: Vec<String>,
    /// (Ordner, Stamm) in Kleinbuchstaben
    groups: HashSet<(String, String)>,
}

impl Hidden {
    pub fn load(conn: &Connection) -> Result<Hidden> {
        let folders = folders(conn)?.iter().map(|f| folder_key(f).to_lowercase()).collect();
        let mut st = conn.prepare("SELECT i.folder, i.stem FROM album_items i JOIN albums a ON a.id = i.album_id WHERE a.secret = 1")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut groups = HashSet::new();
        for row in rows {
            let (f, s) = row?;
            groups.insert((folder_key(&f).to_lowercase(), s.to_lowercase()));
        }
        Ok(Hidden { folders, groups })
    }

    /// Hidden-Liste der Library; ohne Library (oder bei Fehlern) leer.
    pub fn load_default() -> Hidden {
        crate::library::Library::open_default().and_then(|lib| Hidden::load(&lib.conn)).unwrap_or_else(|e| {
            log::warn!("Ausgeblendete Ordner lesen: {e:#}");
            Hidden::default()
        })
    }

    pub fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.groups.is_empty()
    }

    /// Liegt der Ordner in einem ausgeblendeten Ordner (oder ist selbst einer)?
    pub fn folder_hidden(&self, folder: &Path) -> bool {
        if self.folders.is_empty() {
            return false;
        }
        let k = folder_key(&folder.to_string_lossy()).to_lowercase();
        self.folders.iter().any(|f| k == *f || (k.len() > f.len() && k.starts_with(f.as_str()) && k.as_bytes()[f.len()] == b'\\'))
    }

    /// Liegt die Aufnahme (Ordner + Stamm) in einem ausgeblendeten Ordner oder statischen Album?
    pub fn group_hidden(&self, folder: &str, stem: &str) -> bool {
        if self.folder_hidden(Path::new(folder)) {
            return true;
        }
        !self.groups.is_empty() && self.groups.contains(&(folder_key(folder).to_lowercase(), stem.to_lowercase()))
    }

    /// Gehört die Datei (Foto, Sidecar …) zu einem ausgeblendeten Ordner oder einer Aufnahme
    /// eines ausgeblendeten statischen Albums? Die Aufnahme ergibt sich aus dem Dateinamen bis
    /// zu einem Punkt (`A.JPG`, `A.xmp`, `A.JPG.xmp` gehören zu `A`).
    pub fn file_hidden(&self, path: &Path) -> bool {
        let Some(dir) = path.parent() else { return false };
        if self.folder_hidden(dir) {
            return true;
        }
        if self.groups.is_empty() {
            return false;
        }
        let dir = folder_key(&dir.to_string_lossy()).to_lowercase();
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        name.match_indices('.').any(|(i, _)| self.groups.contains(&(dir.clone(), name[..i].to_string())))
    }
}

/// Ereignis-Vorschläge (z. B. die zuletzt in fotoSync verwendeten) ohne Ereignisse, die nur in
/// ausgeblendeten Ordnern vorkommen: Ein Ereignis steckt im Ordnernamen (`20250614_Ausflug`).
/// Kommt es auch in einem sichtbaren Ordner vor oder in keinem bekannten, bleibt es stehen.
/// `reveal` = nichts streichen.
pub fn visible_events(conn: &Connection, events: Vec<String>, reveal: bool) -> Result<Vec<String>> {
    if reveal || events.is_empty() {
        return Ok(events);
    }
    let h = Hidden::load(conn)?;
    if h.folders.is_empty() {
        return Ok(events);
    }
    // Namen der untersten Ordnerebenen (dort stehen Datum und Ereignis), getrennt nach sichtbar/ausgeblendet
    let (mut shown, mut hidden): (HashSet<String>, HashSet<String>) = (HashSet::new(), HashSet::new());
    let mut st = conn.prepare("SELECT DISTINCT folder FROM files")?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        let folder = row?;
        let set = if h.folder_hidden(Path::new(&folder)) { &mut hidden } else { &mut shown };
        for name in folder_key(&folder).rsplit(['\\', '/']).take(3) {
            set.insert(name.trim().to_lowercase());
        }
    }
    let names_event = |names: &HashSet<String>, ev: &str| {
        names.iter().any(|n| n == ev || [b'_', b' ', b'-'].iter().any(|&sep| n.len() > ev.len() && n.ends_with(ev) && n.as_bytes()[n.len() - ev.len() - 1] == sep))
    };
    Ok(events
        .into_iter()
        .filter(|e| {
            let ev = e.trim().to_lowercase();
            ev.is_empty() || !names_event(&hidden, &ev) || names_event(&shown, &ev)
        })
        .collect())
}

/// Markierungen für Tests direkt in der Datenbank setzen.
#[cfg(test)]
pub(crate) mod test_marks {
    use rusqlite::{params, Connection};
    use std::path::Path;

    pub fn hide_folder(conn: &Connection, folder: &Path) {
        conn.execute("INSERT INTO secret_folders (path, added) VALUES (?1, 'x')", [super::folder_key(&folder.to_string_lossy())]).unwrap();
    }

    pub fn hide_album(conn: &Connection, id: i64) {
        conn.execute("UPDATE albums SET secret = 1 WHERE id = ?1", params![id]).unwrap();
    }

    pub fn hide_person(conn: &Connection, id: i64) {
        conn.execute("UPDATE persons SET secret = 1 WHERE id = ?1", params![id]).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_marks::*;
    use super::*;
    use crate::library::Library;
    use crate::meta::Meta;
    use rusqlite::params;

    #[test]
    fn hidden_folders_albums_and_persons() {
        let dir = std::env::temp_dir().join(format!("fotocore-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let open = dir.join("2026\\20261206");
        let aus = dir.join("Aus");
        let sub = aus.join("Sub");
        for d in [&open, &sub] {
            std::fs::create_dir_all(d).unwrap();
        }
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        for p in [open.join("A.JPG"), open.join("B.JPG"), sub.join("C.JPG")] {
            std::fs::write(&p, b"x").unwrap();
            lib.upsert_file(&p, &Meta::default(), "", None).unwrap();
        }
        let visible = |reveal: bool| -> Vec<String> {
            let sql = format!("SELECT stem FROM files f WHERE {} ORDER BY stem", group_visible_sql("f", reveal));
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(visible(false), ["A", "B", "C"]);

        // Ordner ausgeblendet (andere Schreibweise)
        hide_folder(&lib.conn, Path::new(&aus.to_string_lossy().to_uppercase()));
        assert_eq!(visible(false), ["A", "B"]);
        assert_eq!(visible(true), ["A", "B", "C"]);
        let h = Hidden::load(&lib.conn).unwrap();
        assert!(h.folder_hidden(&sub));
        assert!(h.file_hidden(&sub.join("C.JPG.xmp")));
        assert!(!h.folder_hidden(&dir.join("AusX")), "Nachbarordner mit gleichem Anfang");
        assert!(!h.file_hidden(&open.join("A.JPG")));

        // statisches Album ausgeblendet: dessen Aufnahmen
        let al = crate::album::create(&lib.conn, "Privat", None).unwrap();
        crate::album::add_items(&lib.conn, al, &[(open.to_string_lossy().to_string(), "B".into())]).unwrap();
        hide_album(&lib.conn, al);
        assert_eq!(visible(false), ["A"]);
        let h = Hidden::load(&lib.conn).unwrap();
        assert!(h.file_hidden(&open.join("B.RAF")));
        assert!(h.file_hidden(&open.join("b.JPG.xmp")));
        assert!(!h.file_hidden(&open.join("BB.JPG")));
        lib.conn.execute("DELETE FROM secret_folders", []).unwrap();

        // ausgeblendete Person: Foto bleibt sichtbar, ihr Gesicht nur noch ohne Namen
        let erika = crate::faces::get_or_create_person(&lib, "Erika").unwrap();
        lib.conn
            .execute(
                "INSERT INTO faces (path, folder, stem, x, y, w, h, person_id, state) VALUES (?1, ?2, 'A', 0, 0, .1, .1, ?3, 'confirmed')",
                params![open.join("A.JPG").to_string_lossy(), open.to_string_lossy(), erika],
            )
            .unwrap();
        hide_person(&lib.conn, erika);
        assert_eq!(visible(false), ["A", "C"]);
        let fs = crate::faces::faces_of_group(&lib, &open, "A").unwrap();
        assert_eq!(fs.len(), 1);
        assert_eq!((fs[0].person_id, fs[0].state.as_str()), (None, crate::faces::STATE_HIDDEN));
        assert!(crate::faces::persons(&lib).unwrap().iter().all(|p| p.id != erika));
        // ihr Name als Stichwort bleibt verborgen, andere Stichwörter nicht
        let o = open.to_string_lossy();
        crate::keywords::store(&lib.conn, &o, "A", &["erika".into(), "Urlaub".into()], 1).unwrap();
        assert_eq!(crate::keywords::of_group_with(&lib.conn, &o, "A", false).unwrap(), ["Urlaub"]);
        assert_eq!(crate::keywords::of_group_with(&lib.conn, &o, "A", true).unwrap(), ["erika", "Urlaub"]);
        assert!(crate::keywords::all_with(&lib.conn, false).unwrap().iter().all(|(k, _)| k != "erika"));

        // gleichnamige sichtbare Person anlegen und dem Gesicht zuordnen
        use crate::faces;
        assert_eq!(faces::person_by_name(&lib, "Erika").unwrap(), None, "ausgeblendete Person per Name unsichtbar");
        let erika2 = faces::get_or_create_person(&lib, "Erika").unwrap();
        assert_ne!(erika2, erika);
        assert!(faces::rename_person(&lib, erika2, "Erika").is_ok());
        let fid = faces::faces_of_group(&lib, &open, "A").unwrap()[0].id;
        faces::assign(&lib, &[fid], erika2).unwrap();
        let fs = faces::faces_of_group(&lib, &open, "A").unwrap();
        assert_eq!((fs[0].person_id, fs[0].state.as_str()), (Some(erika2), faces::STATE_CONFIRMED));
        // Name als Stichwort jetzt sichtbar (sichtbare Erika auf dem Foto)
        assert_eq!(crate::keywords::of_group_with(&lib.conn, &o, "A", false).unwrap(), ["erika", "Urlaub"]);
        assert!(faces::persons(&lib).unwrap().iter().any(|p| p.id == erika2));
        assert_eq!(faces::person_by_name_any(&lib, "erika").unwrap(), Some(erika), "Sidecar-Namen: zuerst die ausgeblendete");
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_only_from_visible_folders() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let add = |folder: &str| {
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, 'A', 'jpg', 'jpeg', 1, 0)",
                    params![format!("{folder}\\A.jpg"), folder],
                )
                .unwrap();
        };
        add(r"D:\F\2025\20250614_Ausflug");
        add(r"D:\F\2025\20250701_Geheim");
        add(r"D:\F\2025\20250702_Sommerfest");
        add(r"D:\Privat\20250703_Sommerfest");
        hide_folder(&lib.conn, Path::new(r"D:\F\2025\20250701_Geheim"));
        hide_folder(&lib.conn, Path::new(r"D:\Privat"));
        let ev = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let all = ev(&["Ausflug", "geheim", "Sommerfest", "Neu"]);
        // „Geheim“ nur ausgeblendet: weg; „Sommerfest“ auch sichtbar: bleibt; unbekanntes bleibt
        assert_eq!(visible_events(&lib.conn, all.clone(), false).unwrap(), ev(&["Ausflug", "Sommerfest", "Neu"]));
        assert_eq!(visible_events(&lib.conn, all.clone(), true).unwrap(), all);
    }
}
