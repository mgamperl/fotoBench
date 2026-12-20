//! Aktivitäten: Protokoll der Änderungen an der Library mit der Möglichkeit, sie
//! rückgängig zu machen.
//!
//! Jede Änderung (Bewertung, Farbe, Stichwörter, Gesichter/Personen, Alben, Verschieben,
//! reparierte Bilder)
//! wird mit Zeit, Programm, Beschreibung, den betroffenen Aufnahmen und – wo möglich – dem
//! Stand davor ([`Undo`]) in der Tabelle `activity` festgehalten. fotoLib zeigt das im Reiter
//! „Aktivität“ an; [`undo`] stellt den Stand davor wieder her (Sidecars und Library) und
//! markiert den Eintrag als rückgängig gemacht.
//!
//! Die Wahrheit bleibt in den Dateien: Rückgängigmachen schreibt die Sidecars neu wie jede
//! andere Änderung. Spätere Änderungen an denselben Fotos werden dabei überschrieben.
//! Einträge zu ausgeblendeten Ordnern, Alben und Personen erscheinen nie in [`list`].
//! Gespeichert werden höchstens [`KEEP`] Einträge.
//!
//! Wird eine Bilddatei ersetzt (Reparieren), legt [`backup_before_edit`] vorher eine Kopie
//! unter `%LOCALAPPDATA%\fotoSync\edit-backup` ab; Rückgängig stellt sie wieder her (die
//! reparierte Fassung kommt in den Papierkorb). Sicherungen älter als [`BACKUP_DAYS`] Tage
//! werden weggeräumt – die alte Fassung liegt außerdem im Papierkorb.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::xmp::{ColorLabel, Extra, Labels, Pick};
use crate::{faces, tr};

/// So viele Einträge bleiben erhalten (ältere fallen weg).
pub const KEEP: i64 = 5000;

/// Programme, die Einträge schreiben.
pub const FOTOLIB: &str = "fotoLib";
pub const FOTOVIEWER: &str = "fotoViewer";
pub const ASSISTANT: &str = "KI-Assistent";

/// Art der Änderung (gespeichert als Text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Rating,
    Color,
    Keywords,
    Faces,
    Person,
    AlbumAdd,
    AlbumRemove,
    AlbumCreate,
    Move,
    /// Bilddatei bearbeitet (repariert)
    Edit,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Rating => "rating",
            Kind::Color => "color",
            Kind::Keywords => "keywords",
            Kind::Faces => "faces",
            Kind::Person => "person",
            Kind::AlbumAdd => "album_add",
            Kind::AlbumRemove => "album_remove",
            Kind::AlbumCreate => "album_create",
            Kind::Move => "move",
            Kind::Edit => "edit",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        [Kind::Rating, Kind::Color, Kind::Keywords, Kind::Faces, Kind::Person, Kind::AlbumAdd, Kind::AlbumRemove, Kind::AlbumCreate, Kind::Move, Kind::Edit]
            .into_iter()
            .find(|k| k.as_str() == s)
    }

    /// Anzeigename (übersetzt).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Rating => tr!("Bewertung"),
            Kind::Color => tr!("Farbe"),
            Kind::Keywords => tr!("Stichwörter"),
            Kind::Faces => tr!("Gesichter"),
            Kind::Person => tr!("Person"),
            Kind::AlbumAdd | Kind::AlbumRemove | Kind::AlbumCreate => tr!("Album"),
            Kind::Move => tr!("Verschieben"),
            Kind::Edit => tr!("Bearbeitung"),
        }
    }
}

/// Stand einer Aufnahme vor der Änderung (nur die geänderten Teile).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhotoState {
    pub folder: String,
    pub stem: String,
    /// Endungen und JPGs der Aufnahme (zum Schreiben wie beim Bewerten)
    pub exts: Vec<String>,
    pub jpegs: Vec<PathBuf>,
    /// Bewertung davor (Sterne, Pick, zu löschen), wenn sie sich geändert hat
    pub labels: Option<(u8, i8, bool)>,
    /// Farbe davor ([`ColorLabel::to_i64`]), wenn sie sich geändert hat
    pub color: Option<i64>,
    /// durch die Änderung hinzugekommene bzw. entfernte Stichwörter
    pub kw_added: Vec<String>,
    pub kw_removed: Vec<String>,
}

fn pick_code(p: Pick) -> i8 {
    match p {
        Pick::None => 0,
        Pick::Accepted => 1,
        Pick::Rejected => -1,
        Pick::Pending => 2,
    }
}

fn pick_from(c: i8) -> Pick {
    match c {
        1 => Pick::Accepted,
        -1 => Pick::Rejected,
        2 => Pick::Pending,
        _ => Pick::None,
    }
}

impl PhotoState {
    /// Stand vor einer Änderung; `None`, wenn sich nichts geändert hat.
    #[allow(clippy::too_many_arguments)]
    pub fn diff(
        folder: &Path,
        stem: &str,
        exts: &[String],
        jpegs: &[PathBuf],
        labels: (Labels, Labels),
        color: (ColorLabel, ColorLabel),
        keywords: (&[String], &[String]),
    ) -> Option<PhotoState> {
        let has = |list: &[String], k: &str| list.iter().any(|x| x.trim().eq_ignore_ascii_case(k.trim()));
        let kw_added: Vec<String> = keywords.1.iter().filter(|k| !has(keywords.0, k)).cloned().collect();
        let kw_removed: Vec<String> = keywords.0.iter().filter(|k| !has(keywords.1, k)).cloned().collect();
        let (lb, la) = labels;
        let st = PhotoState {
            folder: folder.to_string_lossy().to_string(),
            stem: stem.to_string(),
            exts: exts.to_vec(),
            jpegs: jpegs.to_vec(),
            labels: (lb != la).then_some((lb.rating, pick_code(lb.pick), lb.to_delete)),
            color: (color.0 != color.1).then_some(color.0.to_i64()),
            kw_added,
            kw_removed,
        };
        (st.labels.is_some() || st.color.is_some() || !st.kw_added.is_empty() || !st.kw_removed.is_empty()).then_some(st)
    }
}

/// Aufnahme, auf die sich ein Eintrag bezieht (mit einer Datei für das Vorschaubild).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub folder: String,
    pub stem: String,
    /// eine Bild-/Videodatei der Aufnahme (für das Vorschaubild), leer = unbekannt
    pub path: String,
}

impl Item {
    pub fn new(folder: &Path, stem: &str, path: Option<&Path>) -> Item {
        Item { folder: folder.to_string_lossy().to_string(), stem: stem.to_string(), path: path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default() }
    }
}

/// Daten zum Rückgängigmachen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Undo {
    Photos { photos: Vec<PhotoState> },
    Faces { snap: faces::Snapshot },
    AlbumAdded { album: i64, items: Vec<(String, String)> },
    AlbumRemoved { album: i64, items: Vec<(String, String)> },
    AlbumCreated { album: i64 },
    /// verschoben nach `dest`: (alter Ordner, Stamm, Dateinamen)
    Moved { dest: PathBuf, shots: Vec<(PathBuf, String, Vec<String>)> },
    /// Datei `file` bearbeitet gespeichert: `backup` = Sicherung der alten Fassung
    /// (Original ersetzt) bzw. `None` (neue Kopie, Rückgängig legt sie in den Papierkorb)
    FileEdited { file: PathBuf, backup: Option<PathBuf> },
}

/// Neuer Eintrag.
#[derive(Debug, Clone)]
pub struct Record {
    pub program: String,
    pub kind: Kind,
    /// Beschreibung, wie sie im Reiter erscheint (z. B. „3 Gesichter → Erika“)
    pub label: String,
    pub items: Vec<Item>,
    pub album: Option<i64>,
    /// beteiligte Personen (ausgeblendete Personen blenden den Eintrag aus)
    pub persons: Vec<i64>,
    pub undo: Option<Undo>,
}

impl Record {
    pub fn new(program: &str, kind: Kind, label: impl Into<String>) -> Record {
        Record { program: program.to_string(), kind, label: label.into(), items: Vec::new(), album: None, persons: Vec::new(), undo: None }
    }
}

/// Eintrag für die Anzeige.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    /// lokale Zeit `JJJJ-MM-TTTHH:MM:SS`
    pub at: String,
    pub program: String,
    pub kind: Option<Kind>,
    pub label: String,
    /// die ersten Aufnahmen (höchstens [`LIST_ITEMS`])
    pub items: Vec<Item>,
    pub item_count: usize,
    /// Album (ID, Name; Name leer, wenn es das Album nicht mehr gibt)
    pub album: Option<(i64, String)>,
    pub can_undo: bool,
    /// Zeitpunkt des Rückgängigmachens
    pub undone: Option<String>,
}

/// So viele Aufnahmen je Eintrag liefert [`list`] mit.
pub const LIST_ITEMS: usize = 8;

fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS activity (
            id        INTEGER PRIMARY KEY,
            at        TEXT NOT NULL,
            program   TEXT NOT NULL,
            kind      TEXT NOT NULL,
            label     TEXT NOT NULL,
            album_id  INTEGER,
            persons   TEXT NOT NULL DEFAULT '',
            undo      TEXT,
            undone_at TEXT
        );
        CREATE TABLE IF NOT EXISTS activity_items (
            activity_id INTEGER NOT NULL REFERENCES activity(id) ON DELETE CASCADE,
            folder      TEXT NOT NULL COLLATE NOCASE,
            stem        TEXT NOT NULL COLLATE NOCASE,
            path        TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS activity_items_a ON activity_items(activity_id);",
    )
    .context("Aktivitäten-Tabelle anlegen")?;
    Ok(())
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Eintrag speichern; gibt seine ID zurück. Fehler sollten nur geloggt werden – die
/// Änderung selbst ist dann schon geschehen.
pub fn record(lib: &Library, rec: &Record) -> Result<i64> {
    ensure(&lib.conn)?;
    let undo = rec.undo.as_ref().map(serde_json::to_string).transpose().context("Rückgängig-Daten")?;
    let persons = rec.persons.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO activity (at, program, kind, label, album_id, persons, undo) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![now(), rec.program, rec.kind.as_str(), rec.label, rec.album, persons, undo],
    )?;
    let id = tx.last_insert_rowid();
    {
        let mut st = tx.prepare("INSERT INTO activity_items (activity_id, folder, stem, path) VALUES (?1, ?2, ?3, ?4)")?;
        for it in &rec.items {
            st.execute(params![id, it.folder, it.stem, it.path])?;
        }
    }
    // Älteste Einträge abschneiden
    tx.execute("DELETE FROM activity_items WHERE activity_id <= ?1", [id - KEEP])?;
    tx.execute("DELETE FROM activity WHERE id <= ?1", [id - KEEP])?;
    tx.commit()?;
    Ok(id)
}

/// Wie [`record`], Fehler nur ins Log (für die Aufrufer nach einer erfolgreichen Änderung).
pub fn record_or_log(lib: &Library, rec: &Record) {
    if let Err(e) = record(lib, rec) {
        log::warn!("Aktivität „{}“ speichern: {e:#}", rec.label);
    }
}

/// Wie [`record_or_log`] mit der Standard-Library (für Programme ohne offene Verbindung).
pub fn record_default(rec: &Record) {
    match Library::open_default() {
        Ok(lib) => record_or_log(&lib, rec),
        Err(e) => log::warn!("Aktivität „{}“ speichern: {e:#}", rec.label),
    }
}

/// SQL: Eintrag `a` betrifft nichts Ausgeblendetes.
fn visible_sql() -> String {
    if crate::hidden::revealed() {
        return "1".into();
    }
    format!(
        "NOT EXISTS (SELECT 1 FROM activity_items i WHERE i.activity_id = a.id AND {})
         AND NOT EXISTS (SELECT 1 FROM albums al WHERE al.id = a.album_id AND al.secret = 1)
         AND NOT EXISTS (SELECT 1 FROM persons p WHERE p.secret = 1 AND (',' || a.persons || ',') LIKE ('%,' || p.id || ',%'))",
        crate::hidden::group_hidden_sql("i")
    )
}

/// Die neuesten Einträge (neueste zuerst), ohne Einträge zu ausgeblendeten Inhalten.
/// `kind` filtert nach Art, `before` blättert (nur Einträge mit kleinerer ID).
pub fn list(lib: &Library, limit: usize, kind: Option<Kind>, before: Option<i64>) -> Result<Vec<Entry>> {
    ensure(&lib.conn)?;
    let sql = format!(
        "SELECT a.id, a.at, a.program, a.kind, a.label, a.album_id, (SELECT name FROM albums WHERE id = a.album_id),
                a.undo IS NOT NULL, a.undone_at, (SELECT COUNT(*) FROM activity_items WHERE activity_id = a.id)
         FROM activity a
         WHERE {} AND (?1 IS NULL OR a.kind = ?1) AND (?2 IS NULL OR a.id < ?2)
         ORDER BY a.id DESC LIMIT ?3",
        visible_sql()
    );
    let mut st = lib.conn.prepare(&sql)?;
    let rows = st.query_map(params![kind.map(Kind::as_str), before, limit as i64], |r| {
        Ok(Entry {
            id: r.get(0)?,
            at: r.get(1)?,
            program: r.get(2)?,
            kind: Kind::parse(&r.get::<_, String>(3)?),
            label: r.get(4)?,
            album: r.get::<_, Option<i64>>(5)?.map(|id| (id, String::new())),
            can_undo: r.get(7)?,
            undone: r.get(8)?,
            item_count: r.get::<_, i64>(9)? as usize,
            items: Vec::new(),
        })
        .map(|mut e| {
            if let (Some(a), Ok(Some(name))) = (&mut e.album, r.get::<_, Option<String>>(6)) {
                a.1 = name;
            }
            e
        })
    })?;
    let mut out: Vec<Entry> = rows.collect::<rusqlite::Result<_>>()?;
    let mut st = lib.conn.prepare("SELECT folder, stem, path FROM activity_items WHERE activity_id = ?1 ORDER BY rowid LIMIT ?2")?;
    for e in &mut out {
        e.items = st
            .query_map(params![e.id, LIST_ITEMS as i64], |r| Ok(Item { folder: r.get(0)?, stem: r.get(1)?, path: r.get(2)? }))?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(out)
}

/// Neuester sichtbarer Eintrag, der sich noch rückgängig machen lässt (für Strg+Z).
pub fn last_undoable(lib: &Library) -> Result<Option<Entry>> {
    ensure(&lib.conn)?;
    let sql = format!("SELECT a.id FROM activity a WHERE a.undo IS NOT NULL AND a.undone_at IS NULL AND {} ORDER BY a.id DESC LIMIT 1", visible_sql());
    let Some(id) = lib.conn.query_row(&sql, [], |r| r.get::<_, i64>(0)).optional()? else { return Ok(None) };
    Ok(list(lib, 1, None, Some(id + 1))?.into_iter().next())
}

/// Ergebnis von [`undo`].
#[derive(Debug, Default)]
pub struct Undone {
    pub label: String,
    pub kind: Option<Kind>,
    /// Hinweise zu einzelnen Aufnahmen (der Rest wurde zurückgesetzt)
    pub errors: Vec<String>,
    /// Bilddateien, die sich geändert haben (Vorschauen neu laden)
    pub files: Vec<PathBuf>,
}

/// Macht einen Eintrag rückgängig (Sidecars, Library) und markiert ihn. Kann bei vielen
/// Aufnahmen oder beim Zurückverschieben dauern: nicht im UI-Thread aufrufen.
pub fn undo(lib: &Library, id: i64) -> Result<Undone> {
    ensure(&lib.conn)?;
    let row: Option<(String, String, Option<String>, Option<String>)> = lib
        .conn
        .query_row(&format!("SELECT a.label, a.kind, a.undo, a.undone_at FROM activity a WHERE a.id = ?1 AND {}", visible_sql()), [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((label, kind, data, undone)) = row else { bail!("{}", tr!("Diese Aktivität gibt es nicht (mehr).")) };
    if undone.is_some() {
        bail!("{}", tr!("Diese Aktivität wurde schon rückgängig gemacht."));
    }
    let Some(data) = data else { bail!("{}", tr!("Diese Aktivität lässt sich nicht rückgängig machen.")) };
    let u: Undo = serde_json::from_str(&data).context("Rückgängig-Daten lesen")?;
    let mut out = Undone { label, kind: Kind::parse(&kind), errors: Vec::new(), files: Vec::new() };
    if let Undo::FileEdited { file, .. } = &u {
        out.files.push(file.clone());
    }
    apply_undo(lib, &u, &mut out.errors)?;
    lib.conn.execute("UPDATE activity SET undone_at = ?2 WHERE id = ?1", params![id, now()])?;
    log::info!("Rückgängig gemacht: {} ({} Hinweise)", out.label, out.errors.len());
    Ok(out)
}

/// Sicherungen der Bearbeitungen werden so lange aufgehoben.
pub const BACKUP_DAYS: u64 = 90;

/// Ordner der Sicherungen vor dem Ersetzen einer Bilddatei.
pub fn backup_dir() -> PathBuf {
    crate::paths::local_dir().join("edit-backup")
}

/// Kopiert `path` vor dem Ersetzen in den Sicherungsordner und gibt die Kopie zurück.
/// Räumt dabei alte Sicherungen weg.
pub fn backup_before_edit(path: &Path) -> Result<PathBuf> {
    backup_into(&backup_dir(), path)
}

fn backup_into(dir: &Path, path: &Path) -> Result<PathBuf> {
    let dir = dir.to_path_buf();
    std::fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
    prune_backups(&dir, std::time::Duration::from_secs(BACKUP_DAYS * 86400));
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "datei".into());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f");
    let dest = dir.join(format!("{stamp}_{name}"));
    std::fs::copy(path, &dest).with_context(|| format!("Sicherung von {} anlegen", path.display()))?;
    Ok(dest)
}

fn prune_backups(dir: &Path, age: std::time::Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|el| el > age);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Bearbeitete Datei zurücknehmen (siehe [`Undo::FileEdited`]).
fn undo_file_edit(lib: &Library, file: &Path, backup: Option<&Path>) -> Result<()> {
    match backup {
        Some(b) => {
            if !b.exists() {
                bail!("{}", tr!("Die Sicherung der alten Fassung gibt es nicht mehr – sie liegt noch im Papierkorb."));
            }
            // erst daneben kopieren, dann die bearbeitete Fassung in den Papierkorb
            let tmp = file.with_extension("rueckgaengig.tmp");
            std::fs::copy(b, &tmp).with_context(|| format!("{} zurückholen", file.display()))?;
            if file.exists() {
                if let Err(e) = crate::os::trash(&[file], true) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e.context(format!("{} in den Papierkorb legen", file.display())));
                }
            }
            std::fs::rename(&tmp, file).with_context(|| format!("{} wiederherstellen", file.display()))?;
            let _ = std::fs::remove_file(b);
            let (t, sc) = crate::preview::preview_paths(file);
            let _ = std::fs::remove_file(t);
            let _ = std::fs::remove_file(sc);
            // Originalname der Karte bleibt ("" = unverändert)
            lib.upsert_file(file, &crate::meta::read(file, false), "", None)?;
        }
        None => {
            if file.exists() {
                crate::os::trash(&[file], true).with_context(|| format!("{} in den Papierkorb legen", file.display()))?;
            }
            let p = file.to_string_lossy();
            let tx = lib.conn.unchecked_transaction()?;
            tx.execute("UPDATE persons SET cover_face = NULL WHERE cover_face IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
            tx.execute("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
            for t in ["faces", "face_scans", "analysis", "files"] {
                tx.execute(&format!("DELETE FROM {t} WHERE path = ?1"), [&p])?;
            }
            tx.commit()?;
        }
    }
    Ok(())
}

fn apply_undo(lib: &Library, u: &Undo, errors: &mut Vec<String>) -> Result<()> {
    match u {
        Undo::FileEdited { file, backup } => undo_file_edit(lib, file, backup.as_deref())?,
        Undo::Photos { photos } => {
            let embed = crate::rating::embed_jpeg_setting();
            for p in photos {
                let folder = PathBuf::from(&p.folder);
                let labels = match p.labels {
                    Some((rating, pick, to_delete)) => Labels { rating, pick: pick_from(pick), to_delete },
                    None => crate::rating::read(&folder, &p.stem, &p.exts).unwrap_or_default(),
                };
                let mut extra = Extra { color: p.color.map(ColorLabel::from_i64), ..Default::default() };
                extra.keywords.extend(p.kw_added.iter().map(|k| (k.clone(), false)));
                extra.keywords.extend(p.kw_removed.iter().map(|k| (k.clone(), true)));
                if let Err(e) = crate::rating::write_with(&folder, &p.stem, &p.exts, &p.jpegs, &labels, &extra, embed, Some(lib)) {
                    errors.push(format!("{}: {e:#}", p.stem));
                }
            }
        }
        Undo::Faces { snap } => {
            let (groups, remove) = faces::restore(lib, snap)?;
            for (folder, stem) in groups {
                if let Err(e) = crate::xmp_faces::write_group(lib, &folder, &stem, &remove) {
                    errors.push(format!("{stem}: {e:#}"));
                }
            }
        }
        Undo::AlbumAdded { album, items } => {
            crate::album::remove_items(&lib.conn, *album, items)?;
        }
        Undo::AlbumRemoved { album, items } => {
            if crate::album::get(&lib.conn, *album)?.is_none() {
                bail!("{}", tr!("Das Album gibt es nicht mehr."));
            }
            crate::album::add_items(&lib.conn, *album, items)?;
        }
        Undo::AlbumCreated { album } => {
            // Nur das Album – die Fotos bleiben, wo sie sind
            crate::album::delete(&lib.conn, *album)?;
        }
        Undo::Moved { dest, shots } => {
            let mut by_folder: Vec<(PathBuf, Vec<crate::resort::SrcGroup>)> = Vec::new();
            for (old, stem, names) in shots {
                let media: Vec<PathBuf> = names.iter().map(|n| dest.join(n)).filter(|p| p.exists()).collect();
                if media.is_empty() {
                    errors.push(tr!("{shot}: nicht mehr im Ordner {dir}", shot = stem, dir = dest.display()));
                    continue;
                }
                let video = media.iter().any(|m| crate::group::is_video(m));
                let g = crate::resort::SrcGroup { folder: dest.clone(), stem: stem.clone(), media, video, taken: None };
                match by_folder.iter_mut().find(|(f, _)| f == old) {
                    Some((_, v)) => v.push(g),
                    None => by_folder.push((old.clone(), vec![g])),
                }
            }
            for (old, groups) in by_folder {
                if let Err(e) = std::fs::create_dir_all(&old) {
                    errors.push(format!("{}: {e}", old.display()));
                    continue;
                }
                let rep = crate::resort::move_shots(&groups, &old, Some(lib), |_, _, _| {});
                errors.extend(rep.errors);
            }
        }
    }
    Ok(())
}

/// Beschreibung einer Bewertungsänderung („3 ★“, „Pick“, „zu löschen“ …) für den Eintrag.
pub fn describe_labels(before: Labels, after: Labels, n: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    if before.rating != after.rating {
        parts.push(if after.rating == 0 { tr!("Sterne entfernt").to_string() } else { "★".repeat(after.rating as usize) });
    }
    if before.pick != after.pick {
        parts.push(
            match after.pick {
                Pick::Accepted => tr!("Pick"),
                Pick::Rejected => tr!("Reject"),
                _ => tr!("Markierung entfernt"),
            }
            .to_string(),
        );
    }
    if before.to_delete != after.to_delete {
        parts.push(if after.to_delete { tr!("zu löschen") } else { tr!("„zu löschen“ aufgehoben") }.to_string());
    }
    let what = parts.join(", ");
    if n > 1 { tr!("{what} ({n} Fotos)", what, n) } else { what }
}

/// Zahl der Fotos anhängen („… (3 Fotos)“), bei einem Foto nichts.
pub fn with_count(text: &str, n: usize) -> String {
    if n > 1 { tr!("{what} ({n} Fotos)", what = text, n) } else { text.to_string() }
}

/// So viele Aufnahmen hält ein Gesichter-Eintrag fest (für Anzeige und Ausblenden).
const FACE_ITEMS: usize = 300;

/// Gesichter-/Personen-Änderung mit Eintrag in den Aktivitäten: Stand davor festhalten
/// ([`faces::snapshot`]), `op` ausführen, protokollieren. `op` liefert die neu zu schreibenden
/// Aufnahmen und die dabei neu angelegten Personen. Fehler beim Protokollieren landen nur im Log.
pub fn faces_change(
    lib: &Library,
    program: &str,
    kind: Kind,
    label: &str,
    face_ids: &[i64],
    person_ids: &[i64],
    op: impl FnOnce(&Library) -> Result<(Vec<(PathBuf, String)>, Vec<i64>)>,
) -> Result<Vec<(PathBuf, String)>> {
    let snap = faces::snapshot(lib, face_ids, person_ids);
    let (groups, created) = op(lib)?;
    match snap {
        Ok(mut snap) => {
            snap.created = created.clone();
            let mut rec = Record::new(program, kind, label);
            rec.items = face_items(lib, if face_ids.is_empty() { snap.faces.iter().map(|f| f.0).collect() } else { face_ids.to_vec() });
            rec.persons = person_ids.iter().chain(&created).copied().collect();
            rec.undo = Some(Undo::Faces { snap });
            record_or_log(lib, &rec);
        }
        Err(e) => log::warn!("Stand vor „{label}“ festhalten: {e:#}"),
    }
    Ok(groups)
}

/// Aufnahmen der Gesichter (je Aufnahme einmal, höchstens [`FACE_ITEMS`]).
fn face_items(lib: &Library, ids: Vec<i64>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let Ok(mut st) = lib.conn.prepare("SELECT folder, stem, path FROM faces WHERE id = ?1") else { return out };
    for id in ids {
        if out.len() >= FACE_ITEMS {
            break;
        }
        if let Ok(Some(it)) = st.query_row([id], |r| Ok(Item { folder: r.get(0)?, stem: r.get(1)?, path: r.get(2)? })).optional()
            && !out.iter().any(|o| o.folder.eq_ignore_ascii_case(&it.folder) && o.stem.eq_ignore_ascii_case(&it.stem))
        {
            out.push(it);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Meta;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore_activity_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn record_list_and_hidden() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let mut r = Record::new(FOTOLIB, Kind::Rating, "★★★");
        r.items.push(Item::new(Path::new(r"C:\Fotos\Urlaub"), "a", Some(Path::new(r"C:\Fotos\Urlaub\a.jpg"))));
        record(&lib, &r).unwrap();
        let mut h = Record::new(FOTOLIB, Kind::Keywords, "Stichwort");
        h.items.push(Item::new(Path::new(r"C:\Fotos\Geheim"), "b", None));
        record(&lib, &h).unwrap();
        let p = faces::get_or_create_person(&lib, "Lotte").unwrap();
        let mut f = Record::new(FOTOLIB, Kind::Person, "Lotte umbenannt");
        f.persons.push(p);
        record(&lib, &f).unwrap();
        assert_eq!(list(&lib, 10, None, None).unwrap().len(), 3);
        crate::hidden::test_marks::hide_folder(&lib.conn, Path::new(r"C:\Fotos\Geheim"));
        crate::hidden::test_marks::hide_person(&lib.conn, p);
        let l = list(&lib, 10, None, None).unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].label, "★★★");
        assert_eq!(l[0].items[0].path, r"C:\Fotos\Urlaub\a.jpg");
        assert!(!l[0].can_undo);
        assert_eq!(list(&lib, 10, Some(Kind::Keywords), None).unwrap().len(), 0);
    }

    #[test]
    fn undo_rating_color_keywords() {
        let dir = temp_dir("photos");
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        lib.upsert_file(&dir.join("a.jpg"), &Meta::default(), "a.jpg", None).unwrap();
        let exts = vec!["jpg".to_string()];
        let before = Labels { rating: 2, ..Default::default() };
        crate::rating::write_with(&dir, "a", &exts, &[], &before, &Extra::keyword("Urlaub", true), false, Some(&lib)).unwrap();
        // Änderung: 5 Sterne, Farbe Rot, Stichwort „Weihnachtsmarkt“ statt „Urlaub“
        let after = Labels { rating: 5, ..Default::default() };
        let mut extra = Extra { color: Some(ColorLabel::Red), ..Default::default() };
        extra.keywords = vec![("Urlaub".into(), false), ("Weihnachtsmarkt".into(), true)];
        crate::rating::write_with(&dir, "a", &exts, &[], &after, &extra, false, Some(&lib)).unwrap();
        let st = PhotoState::diff(&dir, "a", &exts, &[], (before, after), (ColorLabel::None, ColorLabel::Red), (&["Urlaub".to_string()], &["Weihnachtsmarkt".to_string()])).unwrap();
        let mut r = Record::new(FOTOLIB, Kind::Rating, describe_labels(before, after, 1));
        r.undo = Some(Undo::Photos { photos: vec![st] });
        let id = record(&lib, &r).unwrap();
        assert_eq!(last_undoable(&lib).unwrap().map(|e| e.id), Some(id));
        let done = undo(&lib, id).unwrap();
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        let (l, c, kws) = crate::rating::read_source_all(&dir.join("a.xmp")).unwrap();
        assert_eq!(l.rating, 2);
        assert_eq!(c, ColorLabel::None);
        assert_eq!(kws, vec!["Urlaub".to_string()]);
        assert!(last_undoable(&lib).unwrap().is_none());
        assert!(undo(&lib, id).is_err(), "nicht zweimal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn faces_change_records_and_undoes() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        lib.conn
            .execute("INSERT INTO faces (path, folder, stem, x, y, w, h, score, state) VALUES ('C:\\Fotos\\a.jpg', 'C:\\Fotos', 'a', 0.1, 0.1, 0.2, 0.2, 0.9, 'new')", [])
            .unwrap();
        let fid = lib.conn.last_insert_rowid();
        faces_change(&lib, FOTOLIB, Kind::Faces, "1 Gesicht → Hanna", &[fid], &[], |lib| {
            let pid = faces::get_or_create_person(lib, "Hanna")?;
            Ok((faces::assign(lib, &[fid], pid)?, vec![pid]))
        })
        .unwrap();
        let e = last_undoable(&lib).unwrap().unwrap();
        assert_eq!(e.items.len(), 1);
        assert_eq!(e.items[0].path, r"C:\Fotos\a.jpg");
        undo(&lib, e.id).unwrap();
        let (p, state): (Option<i64>, String) = lib.conn.query_row("SELECT person_id, state FROM faces WHERE id = ?1", [fid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((p, state.as_str()), (None, "new"));
        assert_eq!(faces::person_by_name(&lib, "Hanna").unwrap(), None, "neu angelegte Person wieder weg");
    }

    #[test]
    fn diff_detects_nothing() {
        let l = Labels::default();
        assert!(PhotoState::diff(Path::new(r"C:\Fotos"), "a", &[], &[], (l, l), (ColorLabel::None, ColorLabel::None), (&[], &[])).is_none());
    }

    #[test]
    fn undo_album_add_and_move() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let id = crate::album::create(&lib.conn, "Urlaub", None).unwrap();
        let items = vec![(r"C:\Fotos".to_string(), "a".to_string())];
        crate::album::add_items(&lib.conn, id, &items).unwrap();
        let mut r = Record::new(FOTOLIB, Kind::AlbumAdd, "Zu Album");
        r.album = Some(id);
        r.undo = Some(Undo::AlbumAdded { album: id, items: items.clone() });
        let a = record(&lib, &r).unwrap();
        assert_eq!(list(&lib, 1, None, None).unwrap()[0].album, Some((id, "Urlaub".to_string())));
        undo(&lib, a).unwrap();
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM album_items WHERE album_id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);

        // Verschieben und zurück
        let dir = temp_dir("move");
        let (src, dest) = (dir.join("alt"), dir.join("neu"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("b.jpg"), b"bild").unwrap();
        std::fs::write(src.join("b.xmp"), b"<x/>").unwrap();
        let g = crate::resort::SrcGroup { folder: src.clone(), stem: "b".into(), media: vec![src.join("b.jpg")], video: false, taken: None };
        let rep = crate::resort::move_shots(&[g], &dest, Some(&lib), |_, _, _| {});
        assert_eq!(rep.moved, 1);
        assert!(dest.join("b.jpg").exists() && !src.join("b.jpg").exists());
        let mut m = Record::new(FOTOLIB, Kind::Move, "Verschoben");
        m.undo = Some(Undo::Moved { dest: dest.clone(), shots: rep.moved_shots.clone() });
        let mid = record(&lib, &m).unwrap();
        let done = undo(&lib, mid).unwrap();
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        assert!(src.join("b.jpg").exists() && src.join("b.xmp").exists() && !dest.join("b.jpg").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_edit_undo_restores_backup() {
        let dir = temp_dir("edit");
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let file = dir.join("urlaub.jpg");
        std::fs::write(&file, b"alte Fassung").unwrap();
        let backup = backup_into(&dir.join("sicherung"), &file).unwrap();
        // bearbeitete Fassung liegt weg (z. B. schon gelöscht): Rückgängig stellt die alte her
        std::fs::remove_file(&file).unwrap();
        let mut r = Record::new(FOTOVIEWER, Kind::Edit, "Repariert: urlaub.jpg");
        r.items.push(Item::new(&dir, "urlaub", Some(&file)));
        r.undo = Some(Undo::FileEdited { file: file.clone(), backup: Some(backup.clone()) });
        let id = record(&lib, &r).unwrap();
        let done = undo(&lib, id).unwrap();
        assert_eq!(done.kind, Some(Kind::Edit));
        assert_eq!(std::fs::read(&file).unwrap(), b"alte Fassung");
        assert!(!backup.exists());
        // fehlt die Sicherung, gibt es eine verständliche Meldung
        let mut r2 = r.clone();
        r2.undo = Some(Undo::FileEdited { file: file.clone(), backup: Some(dir.join("weg.jpg")) });
        let id2 = record(&lib, &r2).unwrap();
        assert!(undo(&lib, id2).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_backups_are_pruned() {
        let dir = temp_dir("prune");
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        prune_backups(&dir, std::time::Duration::from_secs(3600));
        assert!(dir.join("a.jpg").exists());
        prune_backups(&dir, std::time::Duration::ZERO);
        std::thread::sleep(std::time::Duration::from_millis(20));
        prune_backups(&dir, std::time::Duration::ZERO);
        assert!(!dir.join("a.jpg").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
