//! Bildqualität gezielt neu berechnen (Foto/Auswahl, Ordner samt Unterordnern, Album).
//!
//! **Ablauf**: [`queue`] trägt die Aufnahmen in die Tabelle `quality_redo` ein, je mit einem
//! Merker für die klassische Messung (`classic`) und die KI-Bewertung (`ai`). Ein gesetzter
//! Merker macht die gespeicherte Zeile in `quality` bzw. `quality_ai` „nicht aktuell“
//! (`quality::current_sql`, `quality_ai::pending`) – die Hintergrundberechnung nimmt sie also
//! wieder auf, und zwar **vorrangig**: `pending` liefert vorgemerkte Aufnahmen vor allen
//! anderen. Gelöscht wird nichts: Die bisherigen Werte bleiben bis zur Neuberechnung in
//! Anzeige, Filter und Serien stehen.
//!
//! Nach jedem Versuch (gelungen oder nicht) nimmt der Rechner den Merker wieder weg
//! ([`clear`]), damit eine nicht lesbare Datei die Warteschlange nicht dauerhaft blockiert.
//!
//! Welche Aufnahmen zu einem Ordner oder Album gehören, bestimmt [`groups`]: nur Fotos
//! (JPG/PNG/RAW, ohne Videos – wie die Messung selbst) und nur sichtbare Inhalte, außer der
//! Prozess zeigt ausgeblendete gerade an (`reveal`).
//!
//! Die Tabelle ist reiner Zwischenstand (Index), sie trägt keine Daten des Nutzers.

use anyhow::{Result, bail};
use rusqlite::{Connection, params};

use crate::album::{self, AlbumKind};
use crate::hidden;

/// Welche Berechnung neu laufen soll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Klassische Messung (`quality`)
    Classic,
    /// KI-Bewertung (`quality_ai`)
    Ai,
}

impl Part {
    fn column(self) -> &'static str {
        match self {
            Part::Classic => "classic",
            Part::Ai => "ai",
        }
    }
}

/// Umfang einer Neuberechnung.
#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    /// Einzelne Aufnahmen (Ordner, Name ohne Endung)
    Groups(Vec<(String, String)>),
    /// Ordner samt Unterordnern
    Folder(String),
    /// Album (statisch oder dynamisch) nach ID
    Album(i64),
}

/// Legt die Tabelle an (falls nötig).
pub fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS quality_redo (
            folder  TEXT NOT NULL COLLATE NOCASE,
            stem    TEXT NOT NULL COLLATE NOCASE,
            classic INTEGER NOT NULL DEFAULT 0,   -- 1 = klassische Messung neu
            ai      INTEGER NOT NULL DEFAULT 0,   -- 1 = KI-Bewertung neu
            queued  TEXT,                         -- vorgemerkt am
            PRIMARY KEY (folder, stem)
        );",
    )
}

/// SQL: Aufnahme `{a}` ist für `part` vorgemerkt.
pub fn queued_sql(a: &str, part: Part) -> String {
    format!("EXISTS (SELECT 1 FROM quality_redo rq WHERE rq.folder = {a}.folder AND rq.stem = {a}.stem AND rq.{} = 1)", part.column())
}

/// Bedingung „Aufnahme `f` ist ein Foto, das gemessen wird“ (wie `quality::pending`).
const MEASURABLE: &str = "f.kind IN ('jpeg', 'png', 'raw')
     AND NOT EXISTS (SELECT 1 FROM files v WHERE v.folder = f.folder AND v.stem = f.stem AND v.kind = 'video')";

/// Aufnahmen (Ordner, Name) eines Umfangs, die gemessen werden. `reveal`: ausgeblendete
/// Ordner/Alben mitnehmen (nur, wenn der Prozess sie gerade anzeigt; MCP nie).
pub fn groups(conn: &Connection, scope: &Scope, reveal: bool) -> Result<Vec<(String, String)>> {
    let vis = hidden::group_visible_sql("f", reveal);
    let (cond, args): (String, Vec<rusqlite::types::Value>) = match scope {
        Scope::Groups(items) => {
            // Reihenfolge wie übergeben, Doppelte und Nicht-Fotos fallen weg
            let mut st = conn.prepare_cached(&format!("SELECT f.folder, f.stem FROM files f WHERE f.folder = ?1 AND f.stem = ?2 AND {MEASURABLE} AND {vis} LIMIT 1"))?;
            let mut out: Vec<(String, String)> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for (folder, stem) in items {
                if let Some(k) = st.query_map(params![folder, stem], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.next().transpose()?
                    && seen.insert((k.0.to_lowercase(), k.1.to_lowercase()))
                {
                    out.push(k);
                }
            }
            return Ok(out);
        }
        Scope::Folder(dir) => {
            let d = dir.trim_end_matches('\\').to_string();
            if d.is_empty() {
                bail!("Ordner fehlt");
            }
            (
                "(lower(f.folder) = lower(?1) OR lower(substr(f.folder, 1, length(?1) + 1)) = lower(?1 || '\\'))".into(),
                vec![d.into()],
            )
        }
        Scope::Album(id) => {
            let Some(al) = album::get(conn, *id)? else { bail!("Album {id} gibt es nicht") };
            if al.hidden && !reveal {
                bail!("Album {id} gibt es nicht");
            }
            match al.kind {
                AlbumKind::Static => (album::STATIC_MEMBER_SQL.into(), vec![(*id).into()]),
                AlbumKind::Dynamic => {
                    let (c, a) = al.query.sql(true);
                    (c, a.into_iter().map(Into::into).collect())
                }
            }
        }
    };
    let sql = format!(
        "SELECT f.folder, f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         WHERE {MEASURABLE} AND {cond} AND {vis} GROUP BY f.folder, f.stem ORDER BY MAX(f.taken) DESC"
    );
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Merkt Aufnahmen zur Neuberechnung vor (bestehende Merker bleiben gesetzt). Gibt die Zahl
/// der Aufnahmen zurück.
pub fn queue(conn: &Connection, items: &[(String, String)], classic: bool, ai: bool) -> Result<usize> {
    ensure_table(conn)?;
    if !classic && !ai {
        return Ok(0);
    }
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let tx = conn.unchecked_transaction()?;
    {
        let mut st = tx.prepare(
            "INSERT INTO quality_redo (folder, stem, classic, ai, queued) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(folder, stem) DO UPDATE SET classic = max(classic, excluded.classic), ai = max(ai, excluded.ai), queued = excluded.queued",
        )?;
        for (f, s) in items {
            st.execute(params![f, s, classic as i64, ai as i64, now])?;
        }
    }
    tx.commit()?;
    Ok(items.len())
}

/// Nimmt den Merker `part` einer Aufnahme weg (nach einem Versuch, gelungen oder nicht).
pub fn clear(conn: &Connection, folder: &str, stem: &str, part: Part) -> Result<()> {
    ensure_table(conn)?;
    let col = part.column();
    conn.execute(&format!("UPDATE quality_redo SET {col} = 0 WHERE folder = ?1 AND stem = ?2 AND {col} = 1"), params![folder, stem])?;
    conn.execute("DELETE FROM quality_redo WHERE folder = ?1 AND stem = ?2 AND classic = 0 AND ai = 0", params![folder, stem])?;
    Ok(())
}

/// Vorgemerkte Aufnahmen für `part` (älteste Vormerkung zuerst, darin neueste Aufnahme zuerst).
pub fn queued(conn: &Connection, part: Part, limit: usize) -> Result<Vec<(String, String)>> {
    ensure_table(conn)?;
    let mut st = conn.prepare_cached(&format!(
        "SELECT r.folder, r.stem FROM quality_redo r
         WHERE r.{} = 1 ORDER BY r.queued, (SELECT MAX(f.taken) FROM files f WHERE f.folder = r.folder AND f.stem = r.stem) DESC LIMIT ?1",
        part.column()
    ))?;
    Ok(st.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}

/// Noch offene Vormerkungen: (klassisch, KI).
pub fn open_counts(conn: &Connection) -> Result<(usize, usize)> {
    ensure_table(conn)?;
    let (c, a): (i64, i64) = conn.query_row("SELECT IFNULL(SUM(classic), 0), IFNULL(SUM(ai), 0) FROM quality_redo", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok((c as usize, a as usize))
}

/// Alle offenen Vormerkungen: Schlüssel (Ordner, Name in Kleinbuchstaben) → (klassisch, KI).
pub fn open_map(conn: &Connection) -> Result<std::collections::HashMap<(String, String), (bool, bool)>> {
    ensure_table(conn)?;
    let mut st = conn.prepare_cached("SELECT folder, stem, classic, ai FROM quality_redo")?;
    let rows = st.query_map([], |r| {
        Ok(((r.get::<_, String>(0)?.to_lowercase(), r.get::<_, String>(1)?.to_lowercase()), (r.get::<_, i64>(2)? != 0, r.get::<_, i64>(3)? != 0)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Vorgemerkte Aufnahmen, die es nicht mehr gibt (gelöscht, verschoben), aus der Tabelle nehmen.
pub fn prune(conn: &Connection) -> Result<usize> {
    ensure_table(conn)?;
    Ok(conn.execute(
        "DELETE FROM quality_redo WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.folder = quality_redo.folder AND f.stem = quality_redo.stem)",
        [],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use std::path::Path;

    fn add(lib: &Library, path: &str, kind: &str, mtime: i64, taken: &str) {
        let p = Path::new(path);
        lib.conn
            .execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, preview_state) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, 'ok')",
                params![
                    path,
                    p.parent().unwrap().to_string_lossy(),
                    p.file_stem().unwrap().to_string_lossy(),
                    p.extension().unwrap().to_string_lossy(),
                    kind,
                    mtime,
                    taken
                ],
            )
            .unwrap();
    }

    fn keys(v: &[(String, String)]) -> Vec<String> {
        v.iter().map(|(f, s)| format!("{f}\\{s}")).collect()
    }

    #[test]
    fn scope_folder_album_and_hidden() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        add(&lib, r"C:\F\A.JPG", "jpeg", 1, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\A.RAF", "raw", 1, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\Sub\B.JPG", "jpeg", 1, "2025-01-02T10:00:00");
        add(&lib, r"C:\F2\C.JPG", "jpeg", 1, "2025-01-03T10:00:00");
        add(&lib, r"C:\F\V.MP4", "video", 1, "2025-01-04T10:00:00");
        add(&lib, r"C:\F\H.HEIC", "heif", 1, "2025-01-04T10:00:00");
        // Ordner samt Unterordner, ohne F2, ohne Video/HEIF; neueste zuerst
        let g = groups(&lib.conn, &Scope::Folder(r"c:\f\".into()), false).unwrap();
        assert_eq!(keys(&g), vec![r"C:\F\Sub\B", r"C:\F\A"]);
        // ausgeblendeter Unterordner fällt weg (außer reveal)
        lib.conn.execute(r"INSERT INTO secret_folders (path, added) VALUES ('C:\F\Sub', '')", []).unwrap();
        assert_eq!(keys(&groups(&lib.conn, &Scope::Folder(r"C:\F".into()), false).unwrap()), vec![r"C:\F\A"]);
        assert_eq!(groups(&lib.conn, &Scope::Folder(r"C:\F".into()), true).unwrap().len(), 2);
        // einzelne Aufnahmen: Doppelte, Videos und Ausgeblendete fallen weg
        let items = vec![(r"C:\F".to_string(), "a".to_string()), (r"C:\F".into(), "A".into()), (r"C:\F".into(), "V".into()), (r"C:\F\Sub".into(), "B".into())];
        assert_eq!(keys(&groups(&lib.conn, &Scope::Groups(items), false).unwrap()), vec![r"C:\F\A"]);
        // statisches Album; ausgeblendetes Album gibt es für MCP nicht
        let id = album::create(&lib.conn, "S", None).unwrap();
        album::add_items(&lib.conn, id, &[(r"C:\F2".into(), "C".into()), (r"C:\F".into(), "V".into())]).unwrap();
        assert_eq!(keys(&groups(&lib.conn, &Scope::Album(id), false).unwrap()), vec![r"C:\F2\C"]);
        lib.conn.execute("UPDATE albums SET secret = 1 WHERE id = ?1", [id]).unwrap();
        assert!(groups(&lib.conn, &Scope::Album(id), false).is_err());
        assert!(groups(&lib.conn, &Scope::Album(999), false).is_err());
        // Aufnahmen eines ausgeblendeten Albums sind auch anderswo ausgeblendet
        let q = album::Query { folder: r"C:\F2".into(), ..Default::default() };
        let dy = album::create(&lib.conn, "D", Some(&q)).unwrap();
        assert!(groups(&lib.conn, &Scope::Album(dy), false).unwrap().is_empty());
        lib.conn.execute("UPDATE albums SET secret = 0 WHERE id = ?1", [id]).unwrap();
        // dynamisches Album (Filter Ordner)
        assert_eq!(keys(&groups(&lib.conn, &Scope::Album(dy), false).unwrap()), vec![r"C:\F2\C"]);
    }

    #[test]
    fn queue_clear_and_counts() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        add(&lib, r"C:\F\A.JPG", "jpeg", 1, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\B.JPG", "jpeg", 1, "2025-01-02T10:00:00");
        let items = vec![(r"C:\F".to_string(), "A".to_string()), (r"C:\F".into(), "B".into())];
        assert_eq!(queue(&lib.conn, &items, true, false).unwrap(), 2);
        assert_eq!(open_counts(&lib.conn).unwrap(), (2, 0));
        // zweites Vormerken ergänzt nur den Merker
        queue(&lib.conn, &items[..1], false, true).unwrap();
        assert_eq!(open_counts(&lib.conn).unwrap(), (2, 1));
        assert_eq!(keys(&queued(&lib.conn, Part::Ai, 10).unwrap()), vec![r"C:\F\A"]);
        // gleiche Vormerkzeit: neueste Aufnahme zuerst
        assert_eq!(keys(&queued(&lib.conn, Part::Classic, 10).unwrap()), vec![r"C:\F\B", r"C:\F\A"]);
        clear(&lib.conn, r"c:\f", "a", Part::Classic).unwrap();
        assert_eq!(open_counts(&lib.conn).unwrap(), (1, 1));
        assert_eq!(open_map(&lib.conn).unwrap().get(&(r"c:\f".into(), "a".into())), Some(&(false, true)));
        clear(&lib.conn, r"C:\F", "A", Part::Ai).unwrap();
        assert!(!open_map(&lib.conn).unwrap().contains_key(&(r"c:\f".into(), "a".into())));
        // verschwundene Aufnahme fällt beim Aufräumen weg
        lib.conn.execute(r"DELETE FROM files WHERE path = 'C:\F\B.JPG'", []).unwrap();
        assert_eq!(prune(&lib.conn).unwrap(), 1);
        assert_eq!(open_counts(&lib.conn).unwrap(), (0, 0));
    }
}
