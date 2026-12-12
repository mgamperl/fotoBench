//! Verlauf der SD-Karten-Syncs (`%APPDATA%\fotoSync\history.sqlite`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use rusqlite::{params, Connection};

pub fn path() -> PathBuf {
    crate::config::app_dir().join("history.sqlite")
}

#[derive(Debug, Clone, Default)]
pub struct SyncRun {
    pub id: i64,
    /// Zugehöriger Import in der Foto-Library.
    pub import_id: Option<i64>,
    pub started: i64,
    pub ended: i64,
    pub card_id: String,
    pub card_name: String,
    pub drive: String,
    pub event: String,
    pub files: u64,
    pub copied: u64,
    pub copied_bytes: u64,
    pub present: u64,
    pub failed: u64,
    pub deleted: u64,
    pub delete_failed: u64,
    pub cancelled: bool,
    pub ok: bool,
    /// Zielordner, einer pro Zeile.
    pub folders: String,
    /// Fehlermeldungen, eine pro Zeile.
    pub errors: String,
}

/// Einzelne Datei eines Laufs.
#[derive(Debug, Clone, Default)]
pub struct SyncFile {
    pub src: String,
    pub dest: String,
    /// copied | present | failed
    pub outcome: String,
    pub size: u64,
    pub deleted: bool,
}

pub struct History {
    conn: Connection,
}

impl History {
    pub fn open(path: &Path) -> Result<History> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                started INTEGER NOT NULL,
                ended INTEGER NOT NULL,
                card_id TEXT NOT NULL,
                card_name TEXT NOT NULL,
                drive TEXT NOT NULL,
                event TEXT NOT NULL,
                files INTEGER NOT NULL,
                copied INTEGER NOT NULL,
                copied_bytes INTEGER NOT NULL,
                present INTEGER NOT NULL,
                failed INTEGER NOT NULL,
                deleted INTEGER NOT NULL,
                delete_failed INTEGER NOT NULL,
                cancelled INTEGER NOT NULL,
                ok INTEGER NOT NULL,
                folders TEXT NOT NULL,
                errors TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sync_files (
                run INTEGER NOT NULL REFERENCES sync_runs(id) ON DELETE CASCADE,
                src TEXT NOT NULL,
                dest TEXT NOT NULL,
                outcome TEXT NOT NULL,
                size INTEGER NOT NULL,
                deleted INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS sync_files_run ON sync_files(run);",
        )?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let has_import: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('sync_runs') WHERE name = 'import_id'")?
            .exists([])?;
        if !has_import {
            conn.execute_batch("ALTER TABLE sync_runs ADD COLUMN import_id INTEGER")?;
        }
        conn.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS sync_runs_import ON sync_runs(import_id)")?;
        Ok(History { conn })
    }

    pub fn open_default() -> Result<History> {
        History::open(&path())
    }

    pub fn add(&self, run: &SyncRun, files: &[SyncFile]) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO sync_runs (started, ended, card_id, card_name, drive, event, files, copied, copied_bytes, present,
                                    failed, deleted, delete_failed, cancelled, ok, folders, errors, import_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                run.started,
                run.ended,
                run.card_id,
                run.card_name,
                run.drive,
                run.event,
                run.files as i64,
                run.copied as i64,
                run.copied_bytes as i64,
                run.present as i64,
                run.failed as i64,
                run.deleted as i64,
                run.delete_failed as i64,
                run.cancelled as i64,
                run.ok as i64,
                run.folders,
                run.errors,
                run.import_id
            ],
        )?;
        let id = tx.last_insert_rowid();
        {
            let mut st = tx.prepare("INSERT INTO sync_files (run, src, dest, outcome, size, deleted) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            for f in files {
                st.execute(params![id, f.src, f.dest, f.outcome, f.size as i64, f.deleted as i64])?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    /// Nur die `keep` neuesten Läufe behalten (Dateilisten gehen über `ON DELETE CASCADE` mit).
    /// `keep = 0` heißt: nichts löschen. Gibt die Zahl der gelöschten Läufe zurück.
    pub fn prune(&self, keep: u32) -> Result<usize> {
        if keep == 0 {
            return Ok(0);
        }
        Ok(self.conn.execute(
            "DELETE FROM sync_runs WHERE id NOT IN (SELECT id FROM sync_runs ORDER BY started DESC, id DESC LIMIT ?1)",
            [keep as i64],
        )?)
    }

    pub fn runs(&self, limit: usize) -> Vec<SyncRun> {
        let Ok(mut q) = self.conn.prepare(
            "SELECT id, started, ended, card_id, card_name, drive, event, files, copied, copied_bytes, present, failed,
                    deleted, delete_failed, cancelled, ok, folders, errors, import_id
             FROM sync_runs ORDER BY started DESC, id DESC LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let rows = q.query_map([limit as i64], |r| {
            Ok(SyncRun {
                id: r.get(0)?,
                started: r.get(1)?,
                ended: r.get(2)?,
                card_id: r.get(3)?,
                card_name: r.get(4)?,
                drive: r.get(5)?,
                event: r.get(6)?,
                files: r.get::<_, i64>(7)? as u64,
                copied: r.get::<_, i64>(8)? as u64,
                copied_bytes: r.get::<_, i64>(9)? as u64,
                present: r.get::<_, i64>(10)? as u64,
                failed: r.get::<_, i64>(11)? as u64,
                deleted: r.get::<_, i64>(12)? as u64,
                delete_failed: r.get::<_, i64>(13)? as u64,
                cancelled: r.get::<_, i64>(14)? != 0,
                ok: r.get::<_, i64>(15)? != 0,
                folders: r.get(16)?,
                errors: r.get(17)?,
                import_id: r.get(18)?,
            })
        });
        rows.map(|r| r.filter_map(|x| x.ok()).collect()).unwrap_or_default()
    }

    /// Übernimmt frühere Importe aus der Foto-Library, die noch nicht im Verlauf stehen
    /// (Syncs von vor Einführung des Verlaufs). Gibt die Anzahl übernommener Läufe zurück.
    pub fn backfill_from_library(&self, lib: &Connection) -> Result<usize> {
        let known: std::collections::HashSet<i64> = {
            let mut q = self.conn.prepare("SELECT import_id FROM sync_runs WHERE import_id IS NOT NULL")?;
            q.query_map([], |r| r.get::<_, i64>(0))?.filter_map(|x| x.ok()).collect()
        };
        let imports: Vec<(i64, String, String, String)> = {
            let mut q = lib.prepare("SELECT id, started, source, event FROM imports ORDER BY id")?;
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.filter_map(|x| x.ok()).collect()
        };
        let mut n = 0;
        for (id, started, source, event) in imports {
            if known.contains(&id) {
                continue;
            }
            let ts = chrono::NaiveDateTime::parse_from_str(&started, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .and_then(|d| d.and_local_timezone(chrono::Local).earliest())
                .map(|d| d.timestamp())
                .unwrap_or(0);
            let files: Vec<SyncFile> = {
                let mut q = lib.prepare("SELECT path, orig_name, size FROM files WHERE import_id = ?1 ORDER BY path")?;
                q.query_map([id], |r| {
                    Ok(SyncFile { dest: r.get(0)?, src: r.get(1)?, size: r.get::<_, i64>(2)? as u64, outcome: "copied".into(), deleted: false })
                })?
                .filter_map(|x| x.ok())
                .collect()
            };
            let mut folders: Vec<String> = Vec::new();
            for f in &files {
                if let Some(p) = Path::new(&f.dest).parent().map(|p| p.display().to_string())
                    && !folders.contains(&p)
                {
                    folders.push(p);
                }
            }
            let run = SyncRun {
                import_id: Some(id),
                // Kartenname/Ereignis wie beim Import gespeichert
                started: ts,
                ended: ts,
                card_name: source,
                event,
                files: files.len() as u64,
                copied: files.len() as u64,
                copied_bytes: files.iter().map(|f| f.size).sum(),
                ok: true,
                folders: folders.join("
"),
                errors: String::new(),
                // bleibt deutsch gespeichert, die Anzeige übersetzt mit `i18n::t`
                drive: fotocore::tk!("(aus der Library übernommen)").into(),
                ..Default::default()
            };
            self.add(&run, &files)?;
            n += 1;
        }
        Ok(n)
    }

    pub fn files(&self, run: i64) -> Vec<SyncFile> {
        let Ok(mut q) = self.conn.prepare("SELECT src, dest, outcome, size, deleted FROM sync_files WHERE run = ?1 ORDER BY rowid") else {
            return Vec::new();
        };
        let rows = q.query_map([run], |r| {
            Ok(SyncFile { src: r.get(0)?, dest: r.get(1)?, outcome: r.get(2)?, size: r.get::<_, i64>(3)? as u64, deleted: r.get::<_, i64>(4)? != 0 })
        });
        rows.map(|r| r.filter_map(|x| x.ok()).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_newest() {
        let dir = std::env::temp_dir().join(format!("fotosync-hist-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let h = History::open(&dir.join("h.sqlite")).unwrap();
        for i in 0..5 {
            let run = SyncRun { started: 100 + i, ended: 200 + i, card_name: format!("Karte {i}"), ok: true, ..Default::default() };
            let files = vec![SyncFile { src: format!("a{i}"), dest: format!("b{i}"), outcome: "copied".into(), size: 1, deleted: false }];
            h.add(&run, &files).unwrap();
        }
        assert_eq!(h.prune(0).unwrap(), 0);
        assert_eq!(h.prune(2).unwrap(), 3);
        let runs = h.runs(10);
        assert_eq!(runs.iter().map(|r| r.started).collect::<Vec<_>>(), vec![104, 103]);
        // Dateilisten der gelöschten Läufe sind mit weg
        let n: i64 = h.conn.query_row("SELECT COUNT(*) FROM sync_files", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_and_list() {
        let dir = std::env::temp_dir().join(format!("fotosync-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let h = History::open(&dir.join("h.sqlite")).unwrap();
        for i in 0..3 {
            let run = SyncRun { started: 100 + i, ended: 200 + i, card_name: format!("Karte {i}"), copied: 2, ok: true, ..Default::default() };
            let files = vec![
                SyncFile { src: "K:\\DCIM\\A.RAF".into(), dest: "D:\\x\\A.RAF".into(), outcome: "copied".into(), size: 10, deleted: true },
                SyncFile { src: "K:\\DCIM\\B.JPG".into(), dest: "D:\\x\\B.JPG".into(), outcome: "failed".into(), size: 5, deleted: false },
            ];
            h.add(&run, &files).unwrap();
        }
        let runs = h.runs(10);
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].card_name, "Karte 2");
        let f = h.files(runs[0].id);
        assert_eq!(f.len(), 2);
        assert!(f[0].deleted && !f[1].deleted);
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
