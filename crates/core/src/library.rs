//! Foto-Library (SQLite, WAL-Modus, von mehreren Prozessen gleichzeitig nutzbar).
//!
//! Schema v1:
//! * `imports` – ein Eintrag pro Sync bzw. Import
//! * `files` – eine Zeile pro Datei. Dateien im gleichen Ordner mit gleichem
//!   Dateinamen ohne Endung (`folder` + `stem`) bilden eine Gruppe
//!   (z. B. RAF + JPG + HIF derselben Aufnahme).
//!
//! Schema v2 (fotoLib): `labels`, `analysis`, `roots`.
//!
//! Schema v3: `keywords`, `albums`/`album_items`, `persons`, `faces`,
//! `face_rejections`, `face_scans`.
//!
//! Spätere Schema-Erweiterungen laufen über
//! [`MIGRATIONS`]; `PRAGMA user_version` hält die Version.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::meta::Meta;

/// Migrationen in Reihenfolge; Index + 1 = Schema-Version.
pub const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE imports (
    id          INTEGER PRIMARY KEY,
    started     TEXT NOT NULL,              -- ISO 8601, lokale Zeit
    source      TEXT NOT NULL DEFAULT '',   -- z. B. Kartenname
    event       TEXT NOT NULL DEFAULT ''
);
CREATE TABLE files (
    id            INTEGER PRIMARY KEY,
    path          TEXT NOT NULL UNIQUE COLLATE NOCASE,
    folder        TEXT NOT NULL COLLATE NOCASE,
    stem          TEXT NOT NULL COLLATE NOCASE,
    ext           TEXT NOT NULL,
    kind          TEXT NOT NULL,              -- raw | jpeg | heif | video | other
    size          INTEGER NOT NULL,
    mtime         INTEGER NOT NULL,           -- Unix-Sekunden
    taken         TEXT,                       -- ISO 8601, lokale Kamerazeit
    camera        TEXT NOT NULL DEFAULT '',
    lens          TEXT NOT NULL DEFAULT '',
    orig_name     TEXT NOT NULL DEFAULT '',   -- Dateiname auf der Karte
    import_id     INTEGER REFERENCES imports(id),
    preview_state TEXT NOT NULL DEFAULT 'pending'  -- pending | ok | unsupported | failed
);
CREATE INDEX files_group  ON files(folder, stem);
CREATE INDEX files_import ON files(import_id);
CREATE INDEX files_taken  ON files(taken);
"#,
// v2: fotoLib – Bewertungen (Zwischenspeicher der XMP-Sidecars), Analyse, Library-Ordner
r#"
CREATE TABLE labels (
    folder     TEXT NOT NULL COLLATE NOCASE,
    stem       TEXT NOT NULL COLLATE NOCASE,
    rating     INTEGER NOT NULL DEFAULT 0,    -- 0..5
    pick       INTEGER NOT NULL DEFAULT 0,    -- 0 keins, 1 Reject, 2 offen, 3 Pick (wie digiKam:PickLabel)
    to_delete  INTEGER NOT NULL DEFAULT 0,
    xmp_mtime  INTEGER NOT NULL DEFAULT 0,    -- mtime der Sidecar beim letzten Abgleich (0 = keine)
    PRIMARY KEY (folder, stem)
);
CREATE TABLE analysis (
    path        TEXT PRIMARY KEY COLLATE NOCASE,
    mtime       INTEGER NOT NULL,
    focus_x     REAL,                         -- relativ 0..1 im gedrehten Bild
    focus_y     REAL,
    manual      INTEGER NOT NULL DEFAULT 0,
    sharp_focus REAL,                         -- Laplace-Std.-Abw. am Fokuspunkt
    sharp_max   REAL                          -- bestes Feld im Bild
);
CREATE TABLE roots (
    path   TEXT PRIMARY KEY COLLATE NOCASE,
    added  TEXT NOT NULL
);
"#,
// v3: Stichwörter, Alben, Personen und Gesichter
r#"
-- mtime der Sidecar beim letzten Einlesen der Stichwörter (-1 = noch nie)
ALTER TABLE labels ADD COLUMN kw_mtime INTEGER NOT NULL DEFAULT -1;
CREATE TABLE keywords (
    folder   TEXT NOT NULL COLLATE NOCASE,
    stem     TEXT NOT NULL COLLATE NOCASE,
    keyword  TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (folder, stem, keyword)
);
CREATE INDEX keywords_kw ON keywords(keyword);
CREATE TABLE albums (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL,
    kind     TEXT NOT NULL,                  -- static | dynamic
    query    TEXT NOT NULL DEFAULT '',       -- dynamisch: Filter als JSON
    created  TEXT NOT NULL,
    sort     INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE album_items (
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    folder   TEXT NOT NULL COLLATE NOCASE,
    stem     TEXT NOT NULL COLLATE NOCASE,
    added    TEXT NOT NULL,
    PRIMARY KEY (album_id, folder, stem)
);
CREATE TABLE persons (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL UNIQUE COLLATE NOCASE,
    keywords TEXT NOT NULL DEFAULT '',       -- zusätzliche Stichwörter, durch Komma getrennt
    ignored  INTEGER NOT NULL DEFAULT 0,     -- Person ausblenden (keine Vorschläge)
    created  TEXT NOT NULL
);
CREATE TABLE faces (
    id              INTEGER PRIMARY KEY,
    path            TEXT NOT NULL COLLATE NOCASE,   -- analysierte Datei
    folder          TEXT NOT NULL COLLATE NOCASE,   -- Gruppe (wie files/labels)
    stem            TEXT NOT NULL COLLATE NOCASE,
    x REAL NOT NULL, y REAL NOT NULL, w REAL NOT NULL, h REAL NOT NULL,  -- normiert 0..1, gedrehtes Bild, links oben
    score           REAL NOT NULL DEFAULT 0,        -- Sicherheit der Erkennung
    embedding       BLOB,                           -- Merkmalsvektor (f32 little endian)
    model           TEXT NOT NULL DEFAULT '',
    person_id       INTEGER REFERENCES persons(id) ON DELETE SET NULL,
    state           TEXT NOT NULL DEFAULT 'new',    -- new | suggested | confirmed | ignored
    suggested_id    INTEGER REFERENCES persons(id) ON DELETE SET NULL,
    suggested_score REAL,
    source          TEXT NOT NULL DEFAULT 'auto'    -- auto | manual | xmp
);
CREATE INDEX faces_group  ON faces(folder, stem);
CREATE INDEX faces_person ON faces(person_id);
CREATE INDEX faces_state  ON faces(state);
-- abgelehnte Vorschläge: diese Person nie wieder für dieses Gesicht vorschlagen
CREATE TABLE face_rejections (
    face_id   INTEGER NOT NULL REFERENCES faces(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    PRIMARY KEY (face_id, person_id)
);
-- bereits auf Gesichter untersuchte Dateien
CREATE TABLE face_scans (
    path   TEXT PRIMARY KEY COLLATE NOCASE,
    mtime  INTEGER NOT NULL,
    model  TEXT NOT NULL,
    faces  INTEGER NOT NULL DEFAULT 0
);
"#, r#"
-- v4: gewähltes Personenbild (sonst das beste bestätigte Gesicht)
ALTER TABLE persons ADD COLUMN cover_face INTEGER;
"#, r#"
-- v5: Ordner für Personen (z. B. Familie, Freunde, Sonstige)
CREATE TABLE IF NOT EXISTS person_folders (
    id   INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    sort INTEGER NOT NULL DEFAULT 0
);
ALTER TABLE persons ADD COLUMN folder_id INTEGER;
-- Reihenfolge innerhalb des Ordners (gleiche Werte: nach Name)
ALTER TABLE persons ADD COLUMN sort INTEGER NOT NULL DEFAULT 0;
"#, r#"
-- v6: ausgeblendete Ordner, Alben und Personen, siehe `hidden`
CREATE TABLE IF NOT EXISTS secret_folders (
    path  TEXT PRIMARY KEY COLLATE NOCASE,   -- Ordner samt Unterordnern
    added TEXT NOT NULL
);
ALTER TABLE albums ADD COLUMN secret INTEGER NOT NULL DEFAULT 0;
ALTER TABLE persons ADD COLUMN secret INTEGER NOT NULL DEFAULT 0;
"#, r#"
-- v7: Namen nicht mehr eindeutig (eine sichtbare Person darf wie eine ausgeblendete heißen);
-- Tabelle neu anlegen (läuft mit foreign_keys = OFF, siehe `migrate`)
CREATE TABLE persons_v7 (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL COLLATE NOCASE,
    keywords   TEXT NOT NULL DEFAULT '',
    ignored    INTEGER NOT NULL DEFAULT 0,
    created    TEXT NOT NULL,
    cover_face INTEGER,
    folder_id  INTEGER,
    sort       INTEGER NOT NULL DEFAULT 0,
    secret     INTEGER NOT NULL DEFAULT 0
);
INSERT INTO persons_v7 (id, name, keywords, ignored, created, cover_face, folder_id, sort, secret)
    SELECT id, name, keywords, ignored, created, cover_face, folder_id, sort, secret FROM persons;
DROP TABLE persons;
ALTER TABLE persons_v7 RENAME TO persons;
CREATE INDEX persons_name ON persons(name);
"#, r#"
-- v8: aus der Library entfernte Ordner (samt Unterordnern), die beim Einlesen eines
-- übergeordneten Library-Ordners übersprungen werden, siehe `Library::remove_folder`
CREATE TABLE IF NOT EXISTS excluded_folders (
    path  TEXT PRIMARY KEY COLLATE NOCASE,
    added TEXT NOT NULL
);
"#, r#"
-- v9: Schärfe des Gesichtsausschnitts (NULL = noch nicht gemessen), siehe
-- `faces::crop_sharpness`; ganz unscharfe kleine Gesichter bekommen keine Vorschläge
ALTER TABLE faces ADD COLUMN sharpness REAL;
"#, r#"
-- v10: Bildschirmvorschau (2560 px) getrennt von der Miniatur: neue Ordner bekommen zuerst
-- nur Miniaturen, die Bildschirmvorschauen zieht fotoSync im Hintergrund nach.
-- `preview_state` gilt seither nur noch für die Miniatur. Bisher entstanden beide zusammen.
ALTER TABLE files ADD COLUMN screen_state TEXT NOT NULL DEFAULT 'pending';
UPDATE files SET screen_state = preview_state;
"#, r#"
-- v11: Farbmarkierung (`xmp:Label`, 0 keine, 1 rot, 2 gelb, 3 grün, 4 blau, 5 lila), siehe
-- `xmp::ColorLabel`. Vorhandene Sidecars einmal neu einlesen, damit Farben aus Lightroom &
-- Co. ankommen (Bewertung und Stichwörter stehen ohnehin in der Sidecar; das Zurücksetzen
-- steht in `migrate`, weil `kw_mtime` evtl. erst danach nachgerüstet wird).
ALTER TABLE labels ADD COLUMN color INTEGER NOT NULL DEFAULT 0;
"#];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Raw,
    Jpeg,
    Heif,
    Png,
    Video,
    Other,
}

impl Kind {
    pub fn from_ext(ext: &str) -> Kind {
        match ext.to_ascii_lowercase().as_str() {
            e if crate::group::RAW_EXT.contains(&e) => Kind::Raw,
            "jpg" | "jpeg" => Kind::Jpeg,
            "hif" | "heif" | "heic" => Kind::Heif,
            "png" => Kind::Png,
            e if crate::group::VIDEO_EXT.contains(&e) => Kind::Video,
            _ => Kind::Other,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Raw => "raw",
            Kind::Jpeg => "jpeg",
            Kind::Heif => "heif",
            Kind::Png => "png",
            Kind::Video => "video",
            Kind::Other => "other",
        }
    }
}

/// Liegt `path` in `folder` oder ist es `folder` selbst? (Groß-/Kleinschreibung egal)
pub fn path_under(path: &Path, folder: &Path) -> bool {
    let p = path.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let f = folder.to_string_lossy().trim_end_matches('\\').to_lowercase();
    p == f || (p.len() > f.len() && p.starts_with(&f) && p.as_bytes()[f.len()] == b'\\')
}

pub struct Library {
    pub conn: Connection,
}

impl Library {
    pub fn open_default() -> Result<Library> {
        Library::open(&crate::paths::library_path())
    }

    pub fn open(path: &Path) -> Result<Library> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("Library {} öffnen", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let mut lib = Library { conn };
        lib.migrate()?;
        // Tabellen der Filterfelder (Aufnahmedaten, Qualitätswerte …), siehe `filter`
        crate::filter::ensure_tables(&lib.conn)?;
        // SQL-Funktion der Freitextsuche (Bildinhalt), siehe `semantic`
        crate::semantic::register(&lib.conn)?;
        // Tabellen-Statistiken für den Abfrageplaner auffrischen (nur wo nötig, begrenzt):
        // ohne sie wählt SQLite z. B. für „Gesichter einer Aufnahme“ den Index über `state`
        // statt über (folder, stem) – tausendfach langsamer
        if let Err(e) = lib.conn.execute_batch("PRAGMA optimize = 0x10002;") {
            log::debug!("PRAGMA optimize: {e}");
        }
        Ok(lib)
    }

    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        // Tabellen werden teils neu angelegt (v7): Fremdschlüssel währenddessen aus, sonst
        // würde DROP TABLE die Verweise (ON DELETE SET NULL/CASCADE) auslösen
        let pending = (version as usize) < MIGRATIONS.len();
        if pending {
            self.conn.pragma_update(None, "foreign_keys", false)?;
        }
        let res = (|| -> Result<()> {
            for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
                let tx = self.conn.transaction()?;
                tx.execute_batch(sql).with_context(|| format!("Migration {}", i + 1))?;
                tx.pragma_update(None, "user_version", (i + 1) as i64)?;
                tx.commit()?;
            }
            Ok(())
        })();
        if pending {
            self.conn.pragma_update(None, "foreign_keys", true)?;
        }
        res?;
        // `labels.kw_mtime` kam nachträglich in v3: Datenbanken, die v3 schon ohne die
        // Spalte erhalten haben (Zwischenstand), nachrüsten
        if version >= 3 {
            let has: bool = self.conn.query_row("SELECT COUNT(*) FROM pragma_table_info('labels') WHERE name = 'kw_mtime'", [], |r| r.get::<_, i64>(0))? > 0;
            if !has {
                self.conn.execute_batch("ALTER TABLE labels ADD COLUMN kw_mtime INTEGER NOT NULL DEFAULT -1;")?;
            }
        }
        if version >= 2 && version < 11 {
            self.conn.execute_batch("UPDATE labels SET xmp_mtime = -2, kw_mtime = -1 WHERE xmp_mtime > 0;")?;
        }
        Ok(())
    }

    pub fn new_import(&self, source: &str, event: &str) -> Result<i64> {
        let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        self.conn.execute("INSERT INTO imports (started, source, event) VALUES (?1, ?2, ?3)", params![now, source, event])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Trägt eine Datei ein oder aktualisiert sie (gleicher Pfad). Gibt die ID zurück.
    pub fn upsert_file(&self, path: &Path, meta: &Meta, orig_name: &str, import_id: Option<i64>) -> Result<i64> {
        let md = std::fs::metadata(path).with_context(|| format!("{} lesen", path.display()))?;
        let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let folder = path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = path.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        // In der Sidecar geänderte Aufnahmezeit, Kamera und Objektiv („EXIF-Daten ändern“)
        // gelten vor dem EXIF der Datei
        let (side_taken, side) = match ext.is_empty() {
            true => (None, None),
            false => crate::rating::sidecar_meta(Path::new(&folder), &stem, std::slice::from_ref(&ext)).map_or((None, None), |(t, m)| (t, Some(m))),
        };
        let taken = side_taken.or_else(|| meta.taken.map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string()));
        // wie in den Filtern: „NIKON CORPORATION“ + „NIKON Z 6“ → „NIKON Z 6“
        let (camera, lens) = crate::rating::camera_and_lens(&meta.make, &meta.model, &meta.lens, side.as_ref());
        self.conn.execute(
            "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera, lens, orig_name, import_id, preview_state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending')
             ON CONFLICT(path) DO UPDATE SET
               size = excluded.size, mtime = excluded.mtime, taken = excluded.taken, camera = excluded.camera,
               lens = excluded.lens, import_id = COALESCE(excluded.import_id, files.import_id),
               orig_name = CASE WHEN excluded.orig_name <> '' THEN excluded.orig_name ELSE files.orig_name END,
               preview_state = CASE WHEN files.size <> excluded.size OR files.mtime <> excluded.mtime
                                    THEN 'pending' ELSE files.preview_state END,
               screen_state = CASE WHEN files.size <> excluded.size OR files.mtime <> excluded.mtime
                                   THEN 'pending' ELSE files.screen_state END",
            params![
                path.to_string_lossy(),
                folder,
                stem,
                ext,
                Kind::from_ext(&ext).as_str(),
                md.len() as i64,
                mtime,
                taken,
                camera,
                lens,
                orig_name,
                import_id
            ],
        )?;
        let id = self.conn.query_row("SELECT id FROM files WHERE path = ?1", [path.to_string_lossy()], |r| r.get(0))?;
        // Aufnahmedaten für Filter gleich mitspeichern (sonst trägt sie der Hintergrund nach)
        if let Some(v) = &meta.shot {
            let v = crate::exif_values::Values { camera, lens, ..v.clone() };
            crate::exif_values::store(&self.conn, &path.to_string_lossy(), mtime, &v)?;
        }
        Ok(id)
    }

    /// Dateien, deren Vorschau noch fehlt (Videos: Standbild über die Shell, siehe
    /// [`crate::preview::decode_source`]).
    pub fn pending_previews(&self, limit: usize) -> Result<Vec<(i64, PathBuf)>> {
        let mut st = self.conn.prepare(
            "SELECT id, path FROM files WHERE preview_state = 'pending' ORDER BY taken DESC LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get::<_, i64>(0)?, PathBuf::from(r.get::<_, String>(1)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Zustand der Miniatur. Lässt sich die Datei gar nicht dekodieren (`unsupported`,
    /// `failed`), gilt das auch für die Bildschirmvorschau.
    pub fn set_preview_state(&self, id: i64, state: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE files SET preview_state = ?2,
                    screen_state = CASE WHEN ?2 = 'ok' THEN screen_state ELSE ?2 END
             WHERE id = ?1",
            params![id, state],
        )?;
        Ok(())
    }

    /// Dateien mit Miniatur, deren Bildschirmvorschau noch fehlt (neueste zuerst).
    pub fn pending_screens(&self, limit: usize) -> Result<Vec<(i64, PathBuf)>> {
        let mut st = self.conn.prepare(
            "SELECT id, path FROM files WHERE screen_state = 'pending' AND preview_state = 'ok'
             ORDER BY taken DESC LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| Ok((r.get::<_, i64>(0)?, PathBuf::from(r.get::<_, String>(1)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Zustand der Bildschirmvorschau.
    pub fn set_screen_state(&self, id: i64, state: &str) -> Result<()> {
        self.conn.execute("UPDATE files SET screen_state = ?2 WHERE id = ?1", params![id, state])?;
        Ok(())
    }

    /// Führt eine umbenannte oder verschobene Datei in der Library nach.
    /// Gibt `false` zurück, wenn die Datei nicht in der Library ist.
    pub fn move_file(&self, old: &Path, new: &Path) -> Result<bool> {
        let folder = new.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let stem = new.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = new.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let n = self.conn.execute(
            "UPDATE files SET path = ?2, folder = ?3, stem = ?4, ext = ?5 WHERE path = ?1",
            params![old.to_string_lossy(), new.to_string_lossy(), folder, stem, ext],
        )?;
        self.conn.execute("UPDATE OR REPLACE exif_values SET path = ?2 WHERE path = ?1", params![old.to_string_lossy(), new.to_string_lossy()])?;
        Ok(n > 0)
    }

    /// Führt einen umbenannten Ordner (samt Unterordnern) in der Library nach:
    /// Dateien, Bewertungen, Analyse und Library-Ordner. Gibt die alten und neuen
    /// Dateipfade zurück (z. B. für den Vorschau-Cache).
    pub fn move_folder(&self, old: &Path, new: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
        let old_s = old.to_string_lossy().trim_end_matches('\\').to_string();
        let new_s = new.to_string_lossy().trim_end_matches('\\').to_string();
        let tx = self.conn.unchecked_transaction()?;
        let moved: Vec<(PathBuf, PathBuf)> = {
            let mut q = tx.prepare("SELECT path FROM files WHERE lower(substr(path, 1, ?2)) = lower(?1)")?;
            let rows = q.query_map(params![format!("{old_s}\\"), old_s.chars().count() as i64 + 1], |r| r.get::<_, String>(0))?;
            rows.filter_map(|r| r.ok())
                .map(|p| {
                    let rest: String = p.chars().skip(old_s.chars().count()).collect();
                    (PathBuf::from(&p), PathBuf::from(format!("{new_s}{rest}")))
                })
                .collect()
        };
        // Übrig gebliebene Look-Vermerke am Ziel würden das Umbenennen verhindern
        tx.execute(
            "DELETE FROM look_keywords WHERE lower(folder) = lower(?1) OR lower(substr(folder, 1, ?2)) = lower(?1 || '\\')",
            params![new_s, new_s.chars().count() as i64 + 1],
        )?;
        // Präfix ersetzen: exakt `old` oder `old\…`
        for (table, col) in [
            ("files", "path"),
            ("files", "folder"),
            ("labels", "folder"),
            ("analysis", "path"),
            ("roots", "path"),
            ("keywords", "folder"),
            ("album_items", "folder"),
            ("faces", "path"),
            ("faces", "folder"),
            ("face_scans", "path"),
            ("exif_values", "path"),
            ("quality", "path"),
            ("quality", "folder"),
            ("look_keywords", "folder"),
        ] {
            tx.execute(
                &format!(
                    "UPDATE {table} SET {col} = ?2 || substr({col}, ?3)
                     WHERE lower({col}) = lower(?1) OR lower(substr({col}, 1, ?3)) = lower(?1 || '\\')"
                ),
                params![old_s, new_s, old_s.chars().count() as i64 + 1],
            )?;
        }
        tx.commit()?;
        Ok(moved)
    }

    /// Entfernt einen Ordner samt Unterordnern aus der Library – nur die Einträge
    /// (Dateien, Bewertungen, Stichwörter, Analyse, Gesichter, Albumeinträge, Library-Ordner
    /// darin), **nie** Dateien auf der Platte. Liegt der Ordner in einem verbleibenden
    /// Library-Ordner, wird er dort beim Einlesen künftig übersprungen. Gibt die Zahl der
    /// entfernten Dateieinträge zurück.
    pub fn remove_folder(&self, folder: &Path) -> Result<usize> {
        self.remove_folder_with(folder, true)
    }

    /// Wie [`Library::remove_folder`], aber ohne den Ordner künftig zu überspringen – für einen
    /// Ordner, den es auf der Platte nicht mehr gibt (gelöscht).
    pub fn forget_folder(&self, folder: &Path) -> Result<usize> {
        self.remove_folder_with(folder, false)
    }

    fn remove_folder_with(&self, folder: &Path, exclude: bool) -> Result<usize> {
        let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
        anyhow::ensure!(!f.is_empty(), "kein Ordner angegeben");
        let n = f.chars().count() as i64 + 1;
        let under = |col: &str| format!("(lower(rtrim({col}, '\\')) = lower(?1) OR lower(substr({col}, 1, ?2)) = lower(?1 || '\\'))");
        let tx = self.conn.unchecked_transaction()?;
        let files = tx.execute(&format!("DELETE FROM files WHERE {}", under("folder")), params![f, n])?;
        for (table, col) in [
            ("labels", "folder"),
            ("keywords", "folder"),
            ("album_items", "folder"),
            ("analysis", "path"),
            ("faces", "folder"),
            ("face_scans", "path"),
            ("roots", "path"),
            ("excluded_folders", "path"),
            ("exif_values", "path"),
            ("quality", "folder"),
            ("look_keywords", "folder"),
        ] {
            tx.execute(&format!("DELETE FROM {table} WHERE {}", under(col)), params![f, n])?;
        }
        // Liegt der Ordner in einem anderen Library-Ordner: dort künftig überspringen
        let inside: bool = tx.query_row(
            "SELECT COUNT(*) FROM roots WHERE lower(substr(?1, 1, length(rtrim(path, '\\')) + 1)) = lower(rtrim(path, '\\') || '\\')",
            [&f],
            |r| r.get::<_, i64>(0),
        )? > 0;
        if inside && exclude {
            let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
            tx.execute("INSERT OR IGNORE INTO excluded_folders (path, added) VALUES (?1, ?2)", params![f, now])?;
        }
        tx.commit()?;
        Ok(files)
    }

    /// Aus der Library entfernte Ordner (siehe [`Library::remove_folder`]).
    pub fn excluded_folders(&self) -> Result<Vec<PathBuf>> {
        let mut st = self.conn.prepare("SELECT path FROM excluded_folders ORDER BY path")?;
        let rows = st.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn file_id(&self, path: &Path) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT id FROM files WHERE path = ?1", [path.to_string_lossy()], |r| r.get(0)).optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_and_pending() {
        let dir = std::env::temp_dir().join(format!("fotocore-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("20261206_215934_DSCF0064.JPG");
        std::fs::write(&f, b"x").unwrap();
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        let imp = lib.new_import("X-T5", "Test").unwrap();
        let id = lib.upsert_file(&f, &Meta::default(), "DSCF0064.JPG", Some(imp)).unwrap();
        assert_eq!(lib.upsert_file(&f, &Meta::default(), "", None).unwrap(), id);
        assert_eq!(lib.pending_previews(10).unwrap().len(), 1);
        // Bildschirmvorschau erst, wenn die Miniatur da ist
        assert!(lib.pending_screens(10).unwrap().is_empty());
        lib.set_preview_state(id, "ok").unwrap();
        assert!(lib.pending_previews(10).unwrap().is_empty());
        assert_eq!(lib.pending_screens(10).unwrap(), vec![(id, f.clone())]);
        lib.set_screen_state(id, "ok").unwrap();
        assert!(lib.pending_screens(10).unwrap().is_empty());
        // Geänderte Datei: beides neu
        std::fs::write(&f, b"xy").unwrap();
        lib.upsert_file(&f, &Meta::default(), "", None).unwrap();
        assert_eq!(lib.pending_previews(10).unwrap().len(), 1);
        // Nicht dekodierbar: auch keine Bildschirmvorschau mehr versuchen
        lib.set_preview_state(id, "failed").unwrap();
        let screen: String = lib.conn.query_row("SELECT screen_state FROM files WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(screen, "failed");
        drop(lib);
        // Erneutes Öffnen: Migration nicht doppelt
        Library::open(&dir.join("lib.sqlite")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_v10_keeps_existing_screen_previews() {
        let dir = std::env::temp_dir().join(format!("fotocore-lib-v10-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lib.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..9] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 9).unwrap();
            conn.execute_batch(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, preview_state) VALUES
                   ('a.jpg', '', 'a', 'jpg', 'jpeg', 1, 1, 'ok'),
                   ('b.jpg', '', 'b', 'jpg', 'jpeg', 1, 1, 'pending'),
                   ('c.jpg', '', 'c', 'jpg', 'jpeg', 1, 1, 'unsupported');",
            )
            .unwrap();
        }
        let lib = Library::open(&path).unwrap();
        let states: Vec<(String, String)> = lib
            .conn
            .prepare("SELECT path, screen_state FROM files ORDER BY path")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            states,
            [("a.jpg", "ok"), ("b.jpg", "pending"), ("c.jpg", "unsupported")].map(|(a, b)| (a.to_string(), b.to_string()))
        );
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v7_keeps_persons_and_faces() {
        let dir = std::env::temp_dir().join(format!("fotocore-v7-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lib.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            for sql in &MIGRATIONS[..6] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 6).unwrap();
            conn.execute_batch(
                "INSERT INTO persons (id, name, created, secret, sort) VALUES (7, 'Otto', 'x', 1, 3);
                 INSERT INTO faces (path, folder, stem, x, y, w, h, person_id, state, suggested_id) VALUES ('p', 'f', 's', 0, 0, 1, 1, 7, 'confirmed', 7);
                 INSERT INTO face_rejections (face_id, person_id) VALUES (1, 7);",
            )
            .unwrap();
        }
        let lib = Library::open(&path).unwrap();
        let (pid, sid): (i64, i64) = lib.conn.query_row("SELECT person_id, suggested_id FROM faces", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((pid, sid), (7, 7));
        assert_eq!(lib.conn.query_row("SELECT COUNT(*) FROM face_rejections", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        let (hidden, sort): (i64, i64) = lib.conn.query_row("SELECT secret, sort FROM persons WHERE id = 7", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((hidden, sort), (1, 3));
        // gleicher Name jetzt erlaubt, Fremdschlüssel wieder aktiv
        lib.conn.execute("INSERT INTO persons (name, created) VALUES ('otto', 'y')", []).unwrap();
        assert!(lib.conn.execute("DELETE FROM persons WHERE id = 7", []).is_ok());
        assert_eq!(lib.conn.query_row("SELECT COUNT(*) FROM face_rejections", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v3_without_kw_mtime_is_repaired() {
        let dir = std::env::temp_dir().join(format!("fotocore-kwfix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lib.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                conn.execute_batch(&sql.replace("ALTER TABLE labels ADD COLUMN kw_mtime INTEGER NOT NULL DEFAULT -1;", "")).unwrap();
            }
            conn.pragma_update(None, "user_version", 3).unwrap();
        }
        let lib = Library::open(&path).unwrap();
        lib.conn.execute("INSERT INTO labels (folder, stem, kw_mtime) VALUES ('a', 'b', 5)", []).unwrap();
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_folder_rewrites_prefix() {
        let dir = std::env::temp_dir().join(format!("fotocore-mvdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("2026\\12\\20261206");
        let other = dir.join("2026\\12\\20261206x");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(a.join("A.RAF"), b"x").unwrap();
        std::fs::write(other.join("B.RAF"), b"x").unwrap();
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        lib.upsert_file(&a.join("A.RAF"), &Meta::default(), "", None).unwrap();
        lib.upsert_file(&other.join("B.RAF"), &Meta::default(), "", None).unwrap();
        lib.conn.execute("INSERT INTO labels (folder, stem, rating) VALUES (?1, 'A', 3)", [a.to_string_lossy()]).unwrap();
        let new = dir.join("2026\\12\\20261206_Markt");
        let moved = lib.move_folder(&a, &new).unwrap();
        assert_eq!(moved, vec![(a.join("A.RAF"), new.join("A.RAF"))]);
        assert!(lib.file_id(&new.join("A.RAF")).unwrap().is_some());
        assert!(lib.file_id(&other.join("B.RAF")).unwrap().is_some(), "Nachbarordner mit gleichem Anfang bleibt");
        let f: String = lib.conn.query_row("SELECT folder FROM labels WHERE stem = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(f, new.to_string_lossy());
        let f: String = lib.conn.query_row("SELECT folder FROM files WHERE stem = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(f, new.to_string_lossy());
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_kind() {
        assert_eq!(Kind::from_ext("PNG"), Kind::Png);
        assert_eq!(Kind::from_ext("png").as_str(), "png");
    }

    #[test]
    fn path_under_checks_separator() {
        let p = |s: &str| PathBuf::from(s);
        assert!(path_under(&p(r"W:\Fotos\2026"), &p(r"w:\fotos")));
        assert!(path_under(&p(r"W:\Fotos"), &p(r"W:\Fotos\")));
        assert!(path_under(&p(r"W:\Fotos"), &p(r"W:\")));
        assert!(!path_under(&p(r"W:\Fotos2"), &p(r"W:\Fotos")));
        assert!(!path_under(&p(r"W:\"), &p(r"W:\Fotos")));
    }

    #[test]
    fn remove_folder_only_library_entries() {
        let dir = std::env::temp_dir().join(format!("fotocore-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("Fotos");
        let sub = root.join("Urlaub");
        let deep = sub.join("Tag1");
        let other = root.join("Urlaub2");
        for d in [&deep, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        let now = "2026-12-07T10:00:00";
        lib.conn.execute("INSERT INTO roots (path, added) VALUES (?1, ?2)", params![root.to_string_lossy(), now]).unwrap();
        lib.conn.execute("INSERT INTO albums (name, kind, created) VALUES ('Alb', 'static', ?1)", [now]).unwrap();
        lib.conn.execute("INSERT INTO persons (name, created) VALUES ('Erika', ?1)", [now]).unwrap();
        for (d, stem) in [(&sub, "A"), (&deep, "B"), (&other, "C")] {
            let f = d.join(format!("{stem}.PNG"));
            std::fs::write(&f, b"x").unwrap();
            lib.upsert_file(&f, &Meta::default(), "", None).unwrap();
            let (ds, fs) = (d.to_string_lossy().to_string(), f.to_string_lossy().to_string());
            lib.conn.execute("INSERT INTO labels (folder, stem, rating) VALUES (?1, ?2, 3)", params![ds, stem]).unwrap();
            lib.conn.execute("INSERT INTO keywords (folder, stem, keyword) VALUES (?1, ?2, 'x')", params![ds, stem]).unwrap();
            lib.conn.execute("INSERT INTO album_items (album_id, folder, stem, added) VALUES (1, ?1, ?2, ?3)", params![ds, stem, now]).unwrap();
            lib.conn.execute("INSERT INTO analysis (path, mtime) VALUES (?1, 1)", [&fs]).unwrap();
            lib.conn.execute("INSERT INTO face_scans (path, mtime, model) VALUES (?1, 1, 'm')", [&fs]).unwrap();
            lib.conn.execute("INSERT INTO faces (path, folder, stem, x, y, w, h, person_id) VALUES (?1, ?2, ?3, 0, 0, 1, 1, 1)", params![fs, ds, stem]).unwrap();
            lib.conn.execute("INSERT INTO face_rejections (face_id, person_id) VALUES (last_insert_rowid(), 1)", []).unwrap();
        }
        let png: i64 = lib.conn.query_row("SELECT COUNT(*) FROM files WHERE kind = 'png'", [], |r| r.get(0)).unwrap();
        assert_eq!(png, 3);
        let count = |t: &str| lib.conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap();

        // Unterordner (mit nachgestelltem \): Einträge weg, Dateien bleiben, Nachbar bleibt
        let sub_slash = PathBuf::from(format!("{}\\", sub.to_string_lossy()));
        assert_eq!(lib.remove_folder(&sub_slash).unwrap(), 2);
        assert!(sub.join("A.PNG").is_file() && deep.join("B.PNG").is_file(), "Dateien auf der Platte bleiben");
        for t in ["files", "labels", "keywords", "album_items", "analysis", "face_scans", "faces", "face_rejections"] {
            assert_eq!(count(t), 1, "{t}");
        }
        assert!(lib.file_id(&other.join("C.PNG")).unwrap().is_some());
        assert_eq!(count("roots"), 1);
        assert_eq!(count("persons"), 1);
        assert_eq!(lib.excluded_folders().unwrap(), vec![sub.clone()], "in einem Library-Ordner: künftig überspringen");

        // Library-Ordner selbst: Wurzel und Ausschlüsse darunter verschwinden
        assert_eq!(lib.remove_folder(&root).unwrap(), 1);
        assert_eq!(count("roots"), 0);
        assert_eq!(count("files"), 0);
        assert!(lib.excluded_folders().unwrap().is_empty());
        assert!(other.join("C.PNG").is_file());
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
