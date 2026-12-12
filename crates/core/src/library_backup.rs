//! Sicherung der Library-Datenbank (`library.sqlite`) auf die Backup-Platte.
//!
//! Die Library ist nur Index und Zwischenspeicher (die Wahrheit liegt in Dateien und
//! XMP-Sidecars), enthält aber vieles, das sich nur langsam neu aufbauen lässt: Alben,
//! Personen und Gesichter, Qualitätswerte, Prüfsummen. fotoSync legt deshalb bei jedem
//! Backup-Lauf (einstellbar je Job) eine Kopie ab:
//!
//! 1. **Schnappschuss** der laufenden DB mit `VACUUM INTO` in eine Zwischendatei neben der
//!    Library (gleiches Laufwerk wie das Original). `VACUUM INTO` liest in einer Lese-
//!    Transaktion und ist damit konsistent, auch wenn fotoLib/fotoViewer gerade schreiben –
//!    ein einfaches Kopieren der Datei (samt `-wal`) wäre das nicht.
//! 2. **Ausgeblendetes entfernen** ([`strip_hidden`]): alle Zeilen zu ausgeblendeten Ordnern,
//!    Aufnahmen ausgeblendeter statischer Alben, ausgeblendete Alben und Personen samt ihren
//!    Gesichtern und Namens-Stichwörtern, die Liste der ausgeblendeten Ordner selbst.
//!    Ausgeblendete Inhalte gelangen nie auf ein Backup (siehe `hidden`). Im Zweifel wird mehr entfernt als nötig.
//! 3. Mit einem zweiten `VACUUM INTO` landet die bereinigte DB als
//!    `<Ziel>\_fotoSync\library-JJJJMMTT-HHMMSS.sqlite.part` auf der Platte. Dadurch
//!    enthält die Datei keine freien Seiten mit gelöschten (ausgeblendeten) Resten.
//! 4. Prüfung mit `PRAGMA integrity_check`, dann Umbenennen auf den endgültigen Namen.
//! 5. **Aufräumen** ([`prune`]): nur die neuesten `keep` eigenen Kopien bleiben. Gelöscht
//!    werden ausschließlich Dateien, deren Name genau dem Muster der DB-Kopien entspricht.
//!
//! Der Ordner `_fotoSync` beginnt mit „_“ und enthält keine Fotos; das Backup selbst
//! überspringt ihn (wie `_entfernt`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};

use crate::hidden::Hidden;

/// Ordner im Backup-Ziel für die DB-Kopien.
pub const DB_DIR: &str = "_fotoSync";
const PREFIX: &str = "library-";
const SUFFIX: &str = ".sqlite";
const PART: &str = ".part";

/// Ergebnis einer DB-Sicherung.
#[derive(Debug, Clone, Default)]
pub struct DbBackup {
    /// Geschriebene Kopie
    pub path: PathBuf,
    pub bytes: u64,
    /// Entfernte Zeilen mit ausgeblendeten Inhalten
    pub hidden_rows: usize,
    /// Ältere Kopien, die beim Aufräumen gelöscht wurden
    pub pruned: usize,
}

impl DbBackup {
    /// Kurztext für Verlauf und Status, z. B. „library-20261210-101500.sqlite (85 MB)“.
    pub fn text(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        format!("{name} ({})", crate::size_text(self.bytes))
    }
}

/// Eine vorhandene DB-Kopie im Backup-Ziel.
#[derive(Debug, Clone)]
pub struct DbCopy {
    pub path: PathBuf,
    /// Zeitpunkt aus dem Dateinamen
    pub when: chrono::NaiveDateTime,
    pub bytes: u64,
}

/// Ordner der DB-Kopien eines Backup-Ziels.
pub fn db_dir(target: &Path) -> PathBuf {
    target.join(DB_DIR)
}

/// Zeitpunkt aus einem Dateinamen `library-JJJJMMTT-HHMMSS.sqlite` (sonst None – fremde Datei).
fn parse_name(name: &str) -> Option<chrono::NaiveDateTime> {
    let ts = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    if ts.len() != 15 || !ts.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() }) {
        return None;
    }
    chrono::NaiveDateTime::parse_from_str(ts, "%Y%m%d-%H%M%S").ok()
}

/// Vorhandene DB-Kopien im Backup-Ziel, neueste zuerst.
pub fn list_copies(target: &Path) -> Vec<DbCopy> {
    let Ok(rd) = std::fs::read_dir(db_dir(target)) else { return Vec::new() };
    let mut v: Vec<DbCopy> = rd
        .flatten()
        .filter_map(|e| {
            let when = parse_name(&e.file_name().to_string_lossy())?;
            let md = e.metadata().ok().filter(|m| m.is_file())?;
            Some(DbCopy { path: e.path(), when, bytes: md.len() })
        })
        .collect();
    v.sort_by(|a, b| b.when.cmp(&a.when));
    v
}

/// Behält die neuesten `keep` Kopien (mindestens eine) und löscht ältere sowie liegen
/// gebliebene Zwischendateien (`….sqlite.part`) eigener Läufe. Fotos und fremde Dateien
/// werden nie angefasst. Gibt die Zahl der gelöschten Kopien zurück.
pub fn prune(target: &Path, keep: u32) -> Result<usize> {
    let mut removed = 0;
    for c in list_copies(target).into_iter().skip(keep.max(1) as usize) {
        std::fs::remove_file(&c.path).with_context(|| format!("{} löschen", c.path.display()))?;
        removed += 1;
    }
    if let Ok(rd) = std::fs::read_dir(db_dir(target)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.strip_suffix(PART).is_some_and(|n| parse_name(n).is_some()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(removed)
}

/// Wurde die Library (Datei oder ihr WAL) nach `since` (Unix-Sekunden) geändert?
/// Unbekannte Zeiten gelten als geändert.
pub fn changed_since(src: &Path, since: i64) -> bool {
    let mtime = |p: PathBuf| -> Option<i64> {
        let t = std::fs::metadata(p).ok()?.modified().ok()?;
        Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
    };
    let main = mtime(src.to_path_buf());
    let wal = mtime(PathBuf::from(format!("{}-wal", src.display())));
    match main {
        None => true,
        Some(m) => m.max(wal.unwrap_or(0)) >= since,
    }
}

fn remove_db_files(p: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let f = PathBuf::from(format!("{}{suffix}", p.display()));
        let _ = std::fs::remove_file(f);
    }
}

/// Sichert die Library `src` nach `<target>\_fotoSync\` (ohne ausgeblendete Inhalte), prüft die
/// Kopie und räumt ältere Kopien auf (`keep` = so viele Stände bleiben).
pub fn backup_library(src: &Path, target: &Path, keep: u32) -> Result<DbBackup> {
    if !src.is_file() {
        bail!("Library {} nicht gefunden", src.display());
    }
    let dir = db_dir(target);
    std::fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut dest = dir.join(format!("{PREFIX}{stamp}{SUFFIX}"));
    // Zwei Läufe in derselben Sekunde (mehrere Jobs auf einem Ziel): eine Sekunde weiter
    let mut n = 0;
    while dest.exists() && n < 60 {
        n += 1;
        let t = chrono::Local::now() + chrono::Duration::seconds(n);
        dest = dir.join(format!("{PREFIX}{}{SUFFIX}", t.format("%Y%m%d-%H%M%S")));
    }
    let part = PathBuf::from(format!("{}{PART}", dest.display()));
    // Zwischendatei neben der Library: gleiches Laufwerk wie das Original, die ungefilterte
    // Kopie verlässt den Rechner also nie
    let stage = src.with_file_name(format!(".{}-backup-{}.tmp", src.file_stem().unwrap_or_default().to_string_lossy(), std::process::id()));
    remove_db_files(&stage);
    let result = (|| -> Result<DbBackup> {
        {
            let conn = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .with_context(|| format!("Library {} öffnen", src.display()))?;
            conn.busy_timeout(Duration::from_secs(30))?;
            conn.execute("VACUUM INTO ?1", [stage.to_string_lossy()]).context("Schnappschuss der Library")?;
        }
        let hidden_rows;
        {
            let conn = Connection::open(&stage).context("Schnappschuss öffnen")?;
            conn.pragma_update(None, "journal_mode", "DELETE")?;
            hidden_rows = strip_hidden(&conn).context("Ausgeblendete Inhalte entfernen")?;
            let _ = std::fs::remove_file(&part);
            conn.execute("VACUUM INTO ?1", [part.to_string_lossy()]).with_context(|| format!("{} schreiben", part.display()))?;
        }
        verify(&part)?;
        std::fs::rename(&part, &dest).with_context(|| format!("{} umbenennen", part.display()))?;
        let bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        Ok(DbBackup { path: dest.clone(), bytes, hidden_rows, pruned: 0 })
    })();
    remove_db_files(&stage);
    let mut r = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    r.pruned = prune(target, keep)?;
    Ok(r)
}

/// Prüft eine geschriebene Kopie: Integrität und keine Ausblende-Markierungen mehr.
fn verify(path: &Path) -> Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("{} öffnen", path.display()))?;
    let res: Vec<String> = {
        let mut st = conn.prepare("PRAGMA integrity_check")?;
        st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    if res != ["ok"] {
        bail!("Kopie {} ist beschädigt: {}", path.display(), res.join("; "));
    }
    for (table, cond) in [("secret_folders", "1"), ("albums", "secret <> 0"), ("persons", "secret <> 0")] {
        if has_table(&conn, table)? {
            let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {cond}"), [], |r| r.get(0))?;
            if n > 0 {
                bail!("Kopie enthält noch ausgeblendete Einträge ({table})");
            }
        }
    }
    Ok(())
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?.exists([name])?)
}

fn columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut st = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let v = st.query_map([table], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Spalten, die einen Datei- oder Ordnerpfad enthalten (`path`, `…_path`, die beiden
/// Seiten von `image_pairs`).
fn is_path_column(table: &str, col: &str) -> bool {
    let c = col.to_ascii_lowercase();
    c == "path" || c.ends_with("_path") || (table == "image_pairs" && (c == "a" || c == "b"))
}

/// Ist ein Pfad (Datei oder Ordner) ausgeblendet?
fn path_hidden(h: &Hidden, p: &str) -> bool {
    let path = Path::new(p);
    h.folder_hidden(path) || h.file_hidden(path)
}

/// Entfernt aus einer (kopierten!) Library alle ausgeblendeten Inhalte. Gibt die Zahl der
/// gelöschten Zeilen zurück. Geht alle Tabellen durch, damit auch künftige Tabellen mit
/// `folder`/`stem`- oder Pfadspalten erfasst sind.
pub fn strip_hidden(conn: &Connection) -> Result<usize> {
    // Ausgeblendete Ordner und Alben stehen erst ab Schema v6 in der DB
    if !has_table(conn, "secret_folders")? {
        return Ok(0);
    }
    let hidden = Hidden::load(conn)?;
    let tx = conn.unchecked_transaction()?;
    let mut removed = 0usize;

    // Importe, deren Dateien alle ausgeblendet sind, verraten ggf. Ereignisnamen: vormerken
    let mut hidden_imports: Vec<i64> = Vec::new();
    let tables: Vec<String> = {
        let mut st = tx.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'")?;
        st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?
    };

    if !hidden.is_empty() {
        for table in &tables {
            let cols = columns(&tx, table)?;
            let has = |n: &str| cols.iter().any(|c| c.eq_ignore_ascii_case(n));
            let path_cols: Vec<&String> = cols.iter().filter(|c| is_path_column(table, c)).collect();
            let group = has("folder") && has("stem");
            let folder_only = has("folder") && !has("stem");
            let dup_key = table == "dup_ignored" && has("key");
            if !(group || folder_only || dup_key || !path_cols.is_empty()) {
                continue;
            }
            let mut sel: Vec<String> = vec!["rowid".into()];
            if group || folder_only {
                sel.push("folder".into());
            }
            if group {
                sel.push("stem".into());
            }
            if dup_key {
                sel.push("key".into());
            }
            sel.extend(path_cols.iter().map(|c| format!("CAST({} AS TEXT)", quote(c))));
            if table == "files" && has("import_id") {
                sel.push("import_id".into());
            }
            let sql = format!("SELECT {} FROM {}", sel.join(", "), quote(table));
            let mut ids: Vec<i64> = Vec::new();
            {
                let mut st = tx.prepare(&sql)?;
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    let mut i = 1;
                    let text = |i: usize| -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() };
                    let mut hit = false;
                    if group {
                        hit |= hidden.group_hidden(&text(1), &text(2));
                        i = 3;
                    } else if folder_only {
                        hit |= hidden.folder_hidden(Path::new(&text(1)));
                        i = 2;
                    }
                    if dup_key {
                        // „ordner\stamm|ordner\stamm“
                        hit |= text(i).split('|').any(|k| match k.rsplit_once('\\') {
                            Some((f, s)) => hidden.group_hidden(f, s),
                            None => false,
                        });
                        i += 1;
                    }
                    for _ in &path_cols {
                        let p = text(i);
                        hit |= !p.is_empty() && path_hidden(&hidden, &p);
                        i += 1;
                    }
                    if hit {
                        ids.push(r.get(0)?);
                        if table == "files"
                            && let Ok(Some(imp)) = r.get::<_, Option<i64>>(i)
                        {
                            hidden_imports.push(imp);
                        }
                    }
                }
            }
            let mut del = tx.prepare(&format!("DELETE FROM {} WHERE rowid = ?1", quote(table)))?;
            for id in ids {
                removed += del.execute([id])?;
            }
        }
    }

    // Importe ohne verbliebene Datei, die vorher ausgeblendete Dateien hatten
    if has_table(&tx, "imports")? {
        hidden_imports.sort_unstable();
        hidden_imports.dedup();
        for id in hidden_imports {
            removed += tx.execute("DELETE FROM imports WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM files WHERE import_id = ?1)", [id])?;
        }
    }

    // Ausgeblendete Personen: ihre Gesichter, Vorschläge, Namens-Stichwörter, die Person selbst und
    // Personenordner, die nur ausgeblendete Personen enthielten
    if has_table(&tx, "persons")? && columns(&tx, "persons")?.iter().any(|c| c == "secret") {
        let hidden: Vec<(i64, String, Option<i64>)> = {
            let mut st = tx.prepare("SELECT id, name, folder_id FROM persons WHERE secret <> 0")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        let has_faces = has_table(&tx, "faces")?;
        for (id, name, _) in &hidden {
            if has_faces {
                removed += tx.execute("DELETE FROM face_rejections WHERE person_id = ?1 OR face_id IN (SELECT id FROM faces WHERE person_id = ?1)", [id])?;
                removed += tx.execute("DELETE FROM faces WHERE person_id = ?1", [id])?;
                tx.execute(
                    "UPDATE faces SET suggested_id = NULL, suggested_score = NULL, state = CASE WHEN state = 'suggested' THEN 'new' ELSE state END
                     WHERE suggested_id = ?1",
                    [id],
                )?;
            }
            if has_table(&tx, "keywords")? {
                removed += tx.execute("DELETE FROM keywords WHERE keyword = ?1 COLLATE NOCASE", [name])?;
            }
            removed += tx.execute("DELETE FROM persons WHERE id = ?1", [id])?;
        }
        if has_table(&tx, "person_folders")? {
            let mut folders: Vec<i64> = hidden.iter().filter_map(|s| s.2).collect();
            folders.sort_unstable();
            folders.dedup();
            for f in folders {
                removed += tx.execute("DELETE FROM person_folders WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM persons WHERE folder_id = ?1)", [f])?;
            }
        }
    }
    // Verweise auf gelöschte Gesichter (Personenbild, Ablehnungen)
    if has_table(&tx, "faces")? {
        if has_table(&tx, "face_rejections")? {
            removed += tx.execute("DELETE FROM face_rejections WHERE face_id NOT IN (SELECT id FROM faces)", [])?;
        }
        if columns(&tx, "persons")?.iter().any(|c| c == "cover_face") {
            tx.execute("UPDATE persons SET cover_face = NULL WHERE cover_face IS NOT NULL AND cover_face NOT IN (SELECT id FROM faces)", [])?;
        }
    }

    // Ausgeblendete Alben (statische und dynamische) samt Einträgen
    if has_table(&tx, "albums")? && columns(&tx, "albums")?.iter().any(|c| c == "secret") {
        if has_table(&tx, "album_items")? {
            removed += tx.execute("DELETE FROM album_items WHERE album_id IN (SELECT id FROM albums WHERE secret <> 0)", [])?;
        }
        removed += tx.execute("DELETE FROM albums WHERE secret <> 0", [])?;
    }
    // Die Liste der ausgeblendeten Ordner selbst
    removed += tx.execute("DELETE FROM secret_folders", [])?;
    // Statistiken des Abfrageplaners: `sqlite_stat4` enthält Beispielwerte aus den Indizes
    // (also auch ausgeblendete Pfade). Weg damit – `PRAGMA optimize` baut sie beim Öffnen neu auf.
    for t in ["sqlite_stat1", "sqlite_stat3", "sqlite_stat4"] {
        if has_table(&tx, t)? {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
    }
    tx.commit()?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::meta::Meta;
    use rusqlite::params;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore-dbbackup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Library mit sichtbaren und ausgeblendeten Inhalten in vielen Tabellen.
    fn sample(dir: &Path) -> PathBuf {
        let open = dir.join("Fotos\\2026\\Offen");
        let aus = dir.join("Fotos\\AusOrdnerXQ");
        let sub = aus.join("Sub");
        for d in [&open, &sub] {
            std::fs::create_dir_all(d).unwrap();
        }
        let path = dir.join("library.sqlite");
        let lib = Library::open(&path).unwrap();
        let imp_open = lib.new_import("Karte", "Sommerfest").unwrap();
        let imp_hidden = lib.new_import("Karte", "AusEreignisXQ").unwrap();
        for (p, imp) in [(open.join("A.JPG"), imp_open), (open.join("B.JPG"), imp_open), (sub.join("C.JPG"), imp_hidden)] {
            std::fs::write(&p, b"x").unwrap();
            let id = lib.upsert_file(&p, &Meta::default(), "", None).unwrap();
            lib.conn.execute("UPDATE files SET import_id = ?2 WHERE id = ?1", params![id, imp]).unwrap();
        }
        let (o, s) = (open.to_string_lossy().to_string(), sub.to_string_lossy().to_string());
        crate::hidden::test_marks::hide_folder(&lib.conn, &aus);
        // B gehört zu einem ausgeblendeten statischen Album
        let priv_album = crate::album::create(&lib.conn, "PrivatAlbumXQ", None).unwrap();
        crate::album::add_items(&lib.conn, priv_album, &[(o.clone(), "B".into())]).unwrap();
        crate::hidden::test_marks::hide_album(&lib.conn, priv_album);
        let pub_album = crate::album::create(&lib.conn, "Urlaub", None).unwrap();
        crate::album::add_items(&lib.conn, pub_album, &[(o.clone(), "A".into()), (o.clone(), "B".into()), (s.clone(), "C".into())]).unwrap();
        // Bewertungen, Stichwörter, Analyse
        for (f, st) in [(&o, "A"), (&o, "B"), (&s, "C")] {
            lib.conn.execute("INSERT INTO labels (folder, stem, rating) VALUES (?1, ?2, 3)", params![f, st]).unwrap();
            crate::keywords::store(&lib.conn, f, st, &["Sommer".into()], 1).unwrap();
        }
        for p in [open.join("A.JPG"), open.join("B.JPG"), sub.join("C.JPG")] {
            lib.conn.execute("INSERT INTO analysis (path, mtime) VALUES (?1, 1)", [p.to_string_lossy()]).unwrap();
            lib.conn.execute("INSERT INTO face_scans (path, mtime, model) VALUES (?1, 1, 'm')", [p.to_string_lossy()]).unwrap();
        }
        // Personen: sichtbare Ben, ausgeblendete Person mit eigenem Ordner
        let ben = crate::faces::get_or_create_person(&lib, "Ben").unwrap();
        let gp = crate::faces::get_or_create_person(&lib, "AusPersonXQ").unwrap();
        lib.conn.execute("INSERT INTO person_folders (id, name) VALUES (7, 'PersonenOrdnerXQ')", []).unwrap();
        lib.conn.execute("UPDATE persons SET folder_id = 7 WHERE id = ?1", [gp]).unwrap();
        crate::hidden::test_marks::hide_person(&lib.conn, gp);
        let face = |stem: &str, person: Option<i64>, suggested: Option<i64>| {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, person_id, suggested_id, state) VALUES (?1, ?2, ?3, 0, 0, .1, .1, ?4, ?5, ?6)",
                    params![open.join(format!("{stem}.JPG")).to_string_lossy(), o, stem, person, suggested, if person.is_some() { "confirmed" } else { "suggested" }],
                )
                .unwrap();
            lib.conn.last_insert_rowid()
        };
        let gface = face("A", Some(gp), None);
        face("A", Some(ben), None);
        face("A", None, Some(gp));
        lib.conn.execute("INSERT INTO face_rejections (face_id, person_id) VALUES (?1, ?2)", params![gface, ben]).unwrap();
        lib.conn.execute("UPDATE persons SET cover_face = ?1 WHERE id = ?2", params![gface, gp]).unwrap();
        crate::keywords::store(&lib.conn, &o, "A", &["Sommer".into(), "AusPersonXQ".into()], 1).unwrap();
        // Tabellen anderer Module (hier direkt angelegt)
        lib.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS image_pairs (a TEXT NOT NULL COLLATE NOCASE, b TEXT NOT NULL COLLATE NOCASE, sig TEXT NOT NULL, fine REAL, PRIMARY KEY (a, b));
                 CREATE TABLE IF NOT EXISTS dup_ignored (key TEXT PRIMARY KEY, added TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS dup_preferred (folder TEXT PRIMARY KEY COLLATE NOCASE, prio INTEGER NOT NULL);",
            )
            .unwrap();
        let (a, b, c) = (open.join("A.JPG"), open.join("B.JPG"), sub.join("C.JPG"));
        lib.conn.execute("INSERT INTO image_pairs (a, b, sig) VALUES (?1, ?2, 's')", params![a.to_string_lossy(), c.to_string_lossy()]).unwrap();
        lib.conn.execute("INSERT INTO image_pairs (a, b, sig) VALUES (?1, ?2, 's')", params![a.to_string_lossy(), b.to_string_lossy()]).unwrap();
        let k = |f: &str, s: &str| format!("{}\\{}", f.to_lowercase(), s.to_lowercase());
        lib.conn.execute("INSERT INTO dup_ignored (key, added) VALUES (?1, 'x')", [format!("{}|{}", k(&o, "a"), k(&s, "c"))]).unwrap();
        lib.conn.execute("INSERT INTO dup_ignored (key, added) VALUES (?1, 'x')", [format!("{}|{}", k(&o, "a"), k(&o, "x"))]).unwrap();
        lib.conn.execute("INSERT INTO dup_preferred (folder, prio) VALUES (?1, 1)", [&s]).unwrap();
        lib.conn.execute("INSERT INTO dup_preferred (folder, prio) VALUES (?1, 2)", [&o]).unwrap();
        lib.conn.execute("INSERT INTO roots (path, added) VALUES (?1, 'x')", [aus.to_string_lossy()]).unwrap();
        lib.conn.execute("INSERT INTO roots (path, added) VALUES (?1, 'x')", [open.to_string_lossy()]).unwrap();
        path
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn hidden_rows_are_removed_from_copy() {
        let dir = tmp("strip");
        let src = sample(&dir);
        let target = dir.join("Platte\\FotoBackup");
        // Quelle offen halten und mit offener Schreib-Transaktion: Kopie trotzdem konsistent
        let live = Library::open(&src).unwrap();
        let r = backup_library(&src, &target, 5).unwrap();
        drop(live);
        assert!(r.path.starts_with(target.join(DB_DIR)));
        assert!(r.hidden_rows > 0);
        let c = Connection::open(&r.path).unwrap();
        // Sichtbares ist noch da
        assert_eq!(count(&c, "SELECT COUNT(*) FROM files"), 1, "nur A (B im ausgeblendeten Album, C im ausgeblendeten Ordner)");
        assert_eq!(count(&c, "SELECT COUNT(*) FROM labels"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM analysis"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM face_scans"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM album_items"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM albums"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM persons"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM faces"), 2, "Bens Gesicht und der (entfernte) Vorschlag bleiben");
        assert_eq!(count(&c, "SELECT COUNT(*) FROM faces WHERE suggested_id IS NOT NULL"), 0);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM face_rejections"), 0);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM keywords"), 1, "nur „Sommer“ von A");
        assert_eq!(count(&c, "SELECT COUNT(*) FROM imports"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM image_pairs"), 0, "beide Paare enthalten Ausgeblendetes");
        assert_eq!(count(&c, "SELECT COUNT(*) FROM dup_ignored"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM dup_preferred"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM roots"), 1);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM person_folders"), 0);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM secret_folders"), 0);
        // Keine Spur ausgeblendeter Namen in irgendeiner Tabelle …
        let tables: Vec<String> = {
            let mut st = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        for t in &tables {
            for col in columns(&c, t).unwrap() {
                let n = count(&c, &format!("SELECT COUNT(*) FROM {} WHERE CAST({} AS TEXT) LIKE '%XQ%'", quote(t), quote(&col)));
                assert_eq!(n, 0, "{t}.{col} enthält noch Ausgeblendetes");
            }
        }
        drop(c);
        // … und auch nicht in freien Seiten der Datei
        let bytes = std::fs::read(&r.path).unwrap();
        for needle in ["AusOrdnerXQ", "AusPersonXQ", "PrivatAlbumXQ", "PersonenOrdnerXQ", "AusEreignisXQ"] {
            assert!(!bytes.windows(needle.len()).any(|w| w == needle.as_bytes()), "{needle} steht noch in der Datei");
        }
        // Original unverändert, keine Zwischendateien
        let o = Connection::open(&src).unwrap();
        assert_eq!(count(&o, "SELECT COUNT(*) FROM files"), 3);
        assert_eq!(count(&o, "SELECT COUNT(*) FROM secret_folders"), 1);
        drop(o);
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_is_consistent_while_source_is_written() {
        let dir = tmp("live");
        let src = dir.join("library.sqlite");
        let lib = Library::open(&src).unwrap();
        lib.conn.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);").unwrap();
        // Uncommittete Änderung eines anderen Prozesses kommt nicht in die Kopie
        lib.conn.execute_batch("BEGIN; INSERT INTO t VALUES (2);").unwrap();
        let r = backup_library(&src, &dir.join("ziel"), 3).unwrap();
        lib.conn.execute_batch("COMMIT;").unwrap();
        let c = Connection::open(&r.path).unwrap();
        assert_eq!(count(&c, "SELECT COUNT(*) FROM t"), 1);
        let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "delete", "Kopie ohne WAL-Dateien");
        drop(c);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_newest_and_only_touches_own_files() {
        let dir = tmp("prune");
        let target = dir.join("ziel");
        let d = db_dir(&target);
        std::fs::create_dir_all(&d).unwrap();
        for ts in ["20261201-100000", "20261202-100000", "20261203-100000", "20261204-100000"] {
            std::fs::write(d.join(format!("library-{ts}.sqlite")), b"x").unwrap();
        }
        let foreign = ["library-alt.sqlite", "IMG_0001.JPG", "library-20261201-1000.sqlite", "library-20261201-100000.sqlite.bak"];
        for f in foreign {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        std::fs::write(d.join("library-20261205-100000.sqlite.part"), b"x").unwrap();
        assert_eq!(list_copies(&target).len(), 4);
        assert_eq!(prune(&target, 2).unwrap(), 2);
        let left: Vec<String> = list_copies(&target).iter().map(|c| c.path.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(left, ["library-20261204-100000.sqlite", "library-20261203-100000.sqlite"]);
        for f in foreign {
            assert!(d.join(f).exists(), "{f} darf nicht gelöscht werden");
        }
        assert!(!d.join("library-20261205-100000.sqlite.part").exists());
        // keep = 0 behält trotzdem eine
        assert_eq!(prune(&target, 0).unwrap(), 1);
        assert_eq!(list_copies(&target).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_rotates() {
        let dir = tmp("rotate");
        let src = dir.join("library.sqlite");
        drop(Library::open(&src).unwrap());
        let target = dir.join("ziel");
        let d = db_dir(&target);
        std::fs::create_dir_all(&d).unwrap();
        for ts in ["20200101-000000", "20200102-000000", "20200103-000000"] {
            std::fs::write(d.join(format!("library-{ts}.sqlite")), b"x").unwrap();
        }
        let r = backup_library(&src, &target, 2).unwrap();
        assert_eq!(r.pruned, 2);
        let left = list_copies(&target);
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].path, r.path, "neueste zuerst");
        assert!(r.text().starts_with("library-"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
