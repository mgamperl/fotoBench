//! Katalog-Backup auf externe Platten (Spiegel der Ordnerstruktur).
//!
//! Ablauf eines Laufs ([`run`]):
//! 1. Quelle durchlaufen (nur Verzeichniseinträge: Pfad, Größe, Änderungszeit).
//! 2. Mit dem Index vergleichen: neu / geändert / unverändert / fehlend.
//! 3. Umbenennungen erkennen: Eine neue Datei mit Größe und Prüfsumme einer
//!    fehlenden Datei wird auf dem Backup nur umbenannt.
//! 4. Neue und geänderte Dateien kopieren (BLAKE3 beim Lesen, Ziel nach
//!    `FlushFileBuffers` ungepuffert zurücklesen und vergleichen).
//! 5. Unveränderte Dateien: Existenz und Größe auf dem Backup prüfen (billig),
//!    fehlt etwas -> neu kopieren.
//! 6. Im Katalog gelöschte Dateien nach `_entfernt\<Datum>\` verschieben;
//!    nach der Wartefrist endgültig löschen. **Schutz:** Bei Fehlern beim
//!    Durchlaufen der Quelle oder wenn mehr als `max_removal_percent` der
//!    Dateien fehlen, wird nichts entfernt.
//! 7. Prüflauf: ein Teil der gesicherten Dateien wird ungepuffert gelesen und
//!    mit der Prüfsumme verglichen, sodass alle `scrub_days` Tage jede Datei
//!    einmal geprüft ist. Defekte Dateien werden aus der Quelle repariert.
//! 8. Kopie des Index auf die Backup-Platte (`.fotosync-backup-index.sqlite`).
//! 9. Sicherung der Library-Datenbank nach `_fotoSync\library-….sqlite` (wenn beim Job
//!    eingeschaltet; ohne ausgeblendete Inhalte, mehrere Stände), siehe `fotocore::library_backup`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

use crate::config::{BackupPair, EXTRA_DIR};
use crate::sync::hash_file;

pub const INDEX_COPY: &str = ".fotosync-backup-index.sqlite";
pub const REMOVED_DIR: &str = "_entfernt";
const PART_SUFFIX: &str = ".fotosync-part";
const CHUNK: usize = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Laufwerke
// ---------------------------------------------------------------------------

pub use fotocore::backup_state::{list_drives, read_drive_marker, DriveInfo, DRIVE_MARKER};

/// Legt (falls nötig) die ID-Datei auf der Platte an und gibt die ID zurück.
pub fn ensure_drive_marker(root: &str) -> Result<String> {
    if let Some(id) = read_drive_marker(root) {
        return Ok(id);
    }
    let id = crate::card::new_card_id(root);
    let path = Path::new(root).join(DRIVE_MARKER);
    std::fs::write(&path, format!("fotosync-backup-drive-id={id}\n"))?;
    fotocore::os::set_hidden(&path);
    Ok(id)
}

// ---------------------------------------------------------------------------
// Index
// ---------------------------------------------------------------------------

pub use fotocore::backup_state::{index_path, pending_text, RunInfo, REASON_CANCELLED, REASON_ERROR};
use fotocore::{tr, trn};

pub struct Index {
    pub conn: Connection,
}

#[derive(Debug, Clone)]
struct Entry {
    rel: String,
    size: u64,
    mtime: i64,
    hash: String,
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Änderungszeit in 100-ns-Schritten seit 1970 (genau genug für NTFS).
fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| (d.as_nanos() / 100) as i64).unwrap_or(0)
}

impl Index {
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (
                pair TEXT NOT NULL,
                rel TEXT NOT NULL COLLATE NOCASE,
                size INTEGER NOT NULL,
                mtime INTEGER NOT NULL,
                hash TEXT NOT NULL,
                backed_up INTEGER NOT NULL,
                verified INTEGER NOT NULL,
                state TEXT NOT NULL DEFAULT 'ok',      -- ok | removed
                removed_at INTEGER,
                removed_path TEXT,                     -- relativ zum Backup-Ordner
                PRIMARY KEY (pair, rel, state)
             );
             CREATE INDEX IF NOT EXISTS entries_hash ON entries(pair, hash);
             CREATE TABLE IF NOT EXISTS runs (
                pair TEXT PRIMARY KEY,
                last_start INTEGER NOT NULL DEFAULT 0,
                last_end INTEGER NOT NULL DEFAULT 0,
                summary TEXT NOT NULL DEFAULT '',
                ok INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pair TEXT NOT NULL,
                started INTEGER NOT NULL,
                ended INTEGER NOT NULL,
                ok INTEGER NOT NULL,
                cancelled INTEGER NOT NULL,
                summary TEXT NOT NULL,
                copied INTEGER NOT NULL,
                copied_bytes INTEGER NOT NULL,
                removed INTEGER NOT NULL,
                purged INTEGER NOT NULL,
                verified INTEGER NOT NULL,
                repaired INTEGER NOT NULL,
                errors TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS history_pair ON history(pair, started);",
        )?;
        // Spätere Spalten (ältere Datenbanken nachrüsten; Fehler = Spalte gibt es schon)
        for sql in [
            "ALTER TABLE runs ADD COLUMN interrupted TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE runs ADD COLUMN pending_files INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN pending_bytes INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN open_start INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE history ADD COLUMN interrupted TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE history ADD COLUMN pending_files INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE history ADD COLUMN pending_bytes INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN write_mb_s REAL NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN verify_mb_s REAL NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN link TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE runs ADD COLUMN speed_warning TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE history ADD COLUMN write_mb_s REAL NOT NULL DEFAULT 0",
            "ALTER TABLE history ADD COLUMN verify_mb_s REAL NOT NULL DEFAULT 0",
            "ALTER TABLE history ADD COLUMN link TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE history ADD COLUMN speed_warning TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE runs ADD COLUMN db_backup TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE runs ADD COLUMN db_backup_at INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE runs ADD COLUMN db_backup_error TEXT NOT NULL DEFAULT ''",
        ] {
            let _ = conn.execute(sql, []);
        }
        Ok(Index { conn })
    }

    pub fn open_default() -> Result<Index> {
        Index::open(&index_path())
    }

    fn load_ok(&self, pair: &str) -> Result<HashMap<String, Entry>> {
        let mut st = self.conn.prepare("SELECT rel, size, mtime, hash FROM entries WHERE pair = ?1 AND state = 'ok'")?;
        let rows = st.query_map([pair], |r| {
            Ok(Entry { rel: r.get(0)?, size: r.get::<_, i64>(1)? as u64, mtime: r.get(2)?, hash: r.get(3)? })
        })?;
        let mut map = HashMap::new();
        for e in rows {
            let e = e?;
            map.insert(e.rel.to_lowercase(), e);
        }
        Ok(map)
    }

    fn upsert(&self, pair: &str, rel: &str, size: u64, mtime: i64, hash: &str) -> Result<()> {
        let t = now();
        self.conn.execute(
            "INSERT INTO entries (pair, rel, size, mtime, hash, backed_up, verified, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 'ok')
             ON CONFLICT(pair, rel, state) DO UPDATE SET rel = excluded.rel, size = excluded.size, mtime = excluded.mtime,
               hash = excluded.hash, backed_up = excluded.backed_up, verified = excluded.verified",
            params![pair, rel, size as i64, mtime, hash, t],
        )?;
        Ok(())
    }

    pub fn run_info(&self, pair: &str) -> RunInfo {
        fotocore::backup_state::run_info(&self.conn, pair)
    }

    fn set_run(&self, pair: &str, start: i64, end: i64, st: &Stats) -> Result<()> {
        self.conn.execute(
            "INSERT INTO runs (pair, last_start, last_end, summary, ok, interrupted, pending_files, pending_bytes, open_start,
                               write_mb_s, verify_mb_s, link, speed_warning)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11, ?12)
             ON CONFLICT(pair) DO UPDATE SET last_start = excluded.last_start, last_end = excluded.last_end,
               summary = excluded.summary, ok = excluded.ok, interrupted = excluded.interrupted,
               pending_files = excluded.pending_files, pending_bytes = excluded.pending_bytes, open_start = 0,
               write_mb_s = excluded.write_mb_s, verify_mb_s = excluded.verify_mb_s, link = excluded.link,
               speed_warning = excluded.speed_warning",
            params![
                pair,
                start,
                end,
                st.summary(),
                st.ok() as i64,
                st.interrupted.clone().unwrap_or_default(),
                st.pending_files as i64,
                st.pending_bytes as i64,
                st.write_mb_s,
                st.verify_mb_s,
                st.link,
                st.speed_warning.clone().unwrap_or_default()
            ],
        )?;
        Ok(())
    }

    /// Merkt sich das Ergebnis der letzten Sicherung der Library-Datenbank (`error` leer = gelungen;
    /// bei einem Fehler bleibt die zuletzt gelungene Sicherung stehen).
    fn set_db_backup(&self, pair: &str, at: i64, text: &str, error: &str) -> Result<()> {
        if error.is_empty() {
            self.conn.execute(
                "UPDATE runs SET db_backup = ?2, db_backup_at = ?3, db_backup_error = '' WHERE pair = ?1",
                params![pair, text, at],
            )?;
        } else {
            self.conn.execute("UPDATE runs SET db_backup_error = ?2 WHERE pair = ?1", params![pair, error])?;
        }
        Ok(())
    }

    /// Merkt sich den Beginn eines Laufs – endet er nie (fotoSync beendet), sieht man das später.
    fn mark_open(&self, pair: &str, start: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO runs (pair, open_start) VALUES (?1, ?2) ON CONFLICT(pair) DO UPDATE SET open_start = excluded.open_start",
            params![pair, start],
        )?;
        Ok(())
    }

    fn add_history(&self, pair: &str, start: i64, end: i64, st: &Stats) -> Result<()> {
        let errors = st.errors.iter().take(50).cloned().collect::<Vec<_>>().join("
");
        let blocked = st.removal_blocked.clone().map(|b| tr!("Entfernen blockiert: {b}", b));
        let errors = match blocked {
            Some(b) if errors.is_empty() => b,
            Some(b) => format!("{b}
{errors}"),
            None => errors,
        };
        self.conn.execute(
            "INSERT INTO history (pair, started, ended, ok, cancelled, summary, copied, copied_bytes, removed, purged, verified, repaired, errors,
                                  interrupted, pending_files, pending_bytes, write_mb_s, verify_mb_s, link, speed_warning)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                pair,
                start,
                end,
                st.ok() as i64,
                st.cancelled as i64,
                st.summary(),
                st.copied as i64,
                st.copied_bytes as i64,
                st.removed as i64,
                st.purged as i64,
                st.verified as i64,
                st.repaired as i64,
                errors,
                st.interrupted.clone().unwrap_or_default(),
                st.pending_files as i64,
                st.pending_bytes as i64,
                st.write_mb_s,
                st.verify_mb_s,
                st.link,
                st.speed_warning.clone().unwrap_or_default()
            ],
        )?;
        // Verlauf auf die eingestellte Zahl Läufe je Backup begrenzen (0 = alle behalten)
        let keep = crate::config::Config::load().map(|c| c.history_keep_backups).unwrap_or(500);
        if keep > 0 {
            self.conn.execute(
                "DELETE FROM history WHERE pair = ?1 AND id NOT IN (SELECT id FROM history WHERE pair = ?1 ORDER BY started DESC LIMIT ?2)",
                params![pair, keep as i64],
            )?;
        }
        Ok(())
    }

    /// Letzte Läufe, neueste zuerst (`pair` = None: alle Backups).
    pub fn history(&self, pair: Option<&str>, limit: usize) -> Vec<HistoryEntry> {
        let sql = "SELECT pair, started, ended, ok, cancelled, summary, copied, copied_bytes, removed, purged, verified, repaired, errors,
                          interrupted, pending_files, pending_bytes, write_mb_s, verify_mb_s, link, speed_warning
                   FROM history WHERE (?1 IS NULL OR pair = ?1) ORDER BY started DESC, id DESC LIMIT ?2";
        let Ok(mut q) = self.conn.prepare(sql) else { return Vec::new() };
        let rows = q.query_map(params![pair, limit as i64], |r| {
            Ok(HistoryEntry {
                pair: r.get(0)?,
                started: r.get(1)?,
                ended: r.get(2)?,
                ok: r.get::<_, i64>(3)? != 0,
                cancelled: r.get::<_, i64>(4)? != 0,
                summary: r.get(5)?,
                copied: r.get::<_, i64>(6)? as u64,
                copied_bytes: r.get::<_, i64>(7)? as u64,
                removed: r.get::<_, i64>(8)? as u64,
                purged: r.get::<_, i64>(9)? as u64,
                verified: r.get::<_, i64>(10)? as u64,
                repaired: r.get::<_, i64>(11)? as u64,
                errors: r.get(12)?,
                interrupted: r.get(13)?,
                pending_files: r.get::<_, i64>(14)? as u64,
                pending_bytes: r.get::<_, i64>(15)? as u64,
                write_mb_s: r.get(16)?,
                verify_mb_s: r.get(17)?,
                link: r.get(18)?,
                speed_warning: r.get(19)?,
            })
        });
        match rows {
            Ok(r) => r.filter_map(|x| x.ok()).collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn forget_pair(&self, pair: &str) -> Result<()> {
        self.conn.execute("DELETE FROM history WHERE pair = ?1", [pair])?;
        self.conn.execute("DELETE FROM entries WHERE pair = ?1", [pair])?;
        self.conn.execute("DELETE FROM runs WHERE pair = ?1", [pair])?;
        Ok(())
    }
}

pub use fotocore::backup_state::{cancel_request_path, now_request_path, read_live, write_live, Live};

/// Ein Eintrag im Backup-Verlauf.
#[derive(Debug, Clone, Default)]
pub struct HistoryEntry {
    pub pair: String,
    pub started: i64,
    pub ended: i64,
    pub ok: bool,
    pub cancelled: bool,
    pub summary: String,
    pub copied: u64,
    pub copied_bytes: u64,
    pub removed: u64,
    pub purged: u64,
    pub verified: u64,
    pub repaired: u64,
    pub errors: String,
    /// Grund, wenn der Lauf nicht fertig wurde (leer = fertig).
    pub interrupted: String,
    pub pending_files: u64,
    pub pending_bytes: u64,
    pub write_mb_s: f64,
    pub verify_mb_s: f64,
    pub link: String,
    pub speed_warning: String,
}

// ---------------------------------------------------------------------------
// Lauf
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub source_files: usize,
    pub source_bytes: u64,
    pub copied: usize,
    pub copied_bytes: u64,
    pub renamed: usize,
    #[allow(dead_code)]
    pub restored: usize,
    pub removed: usize,
    pub purged: usize,
    pub verified: usize,
    pub repaired: usize,
    pub removal_blocked: Option<String>,
    pub errors: Vec<String>,
    pub cancelled: bool,
    /// Lauf nicht fertig geworden (Platte getrennt, abgebrochen …).
    pub interrupted: Option<String>,
    /// Beim Abbruch noch nicht gesichert.
    pub pending_files: usize,
    pub pending_bytes: u64,
    /// Gemessene Datenraten der Platte (0 = nicht gemessen).
    pub write_mb_s: f64,
    pub verify_mb_s: f64,
    /// Anbindung, z. B. „USB 3.2 Gen 2 (10 Gbit/s)“.
    pub link: String,
    /// Verbindung oder Datenrate passt nicht zur Platte.
    pub speed_warning: Option<String>,
    /// Gesicherte Library-Datenbank, z. B. „library-20261210-101500.sqlite (85 MB)“ (leer = keine).
    pub db_backup: String,
}

/// Fehler, der den Lauf beendet, ohne jede weitere Datei als Fehler zu zählen.
#[derive(Debug)]
struct Interrupted(String);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Interrupted {}

/// Nach so vielen Kopierfehlern in Folge gilt die Platte als nicht mehr ansprechbar.
const MAX_ERRORS_IN_A_ROW: usize = 10;

/// Ist der Zielordner noch erreichbar? Sonst Abbruch mit „Platte getrennt“.
fn check_drive(tgt_root: &Path, drive_root: &str) -> Result<()> {
    if tgt_root.is_dir() {
        return Ok(());
    }
    Err(Interrupted(tr!("Platte {drive} wurde getrennt", drive = drive_root.trim_end_matches('\\'))).into())
}

impl Stats {
    /// Unterbrochen, weil die Platte weg war – geht beim nächsten Anstecken weiter.
    pub fn drive_lost(&self) -> bool {
        self.interrupted.as_deref().is_some_and(|r| r != REASON_CANCELLED && r != REASON_ERROR)
    }

    /// Fertig und ohne Fehler?
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && !self.cancelled && self.interrupted.is_none()
    }

    pub fn summary(&self) -> String {
        // Landet auch im Verlauf (in der Sprache, die beim Lauf eingestellt war)
        let mut parts = vec![trn!(self.source_files, "{n} Datei im Katalog", "{n} Dateien im Katalog")];
        if self.copied > 0 {
            parts.push(tr!("{n} gesichert ({size})", n = self.copied, size = crate::system::format_bytes(self.copied_bytes)));
        }
        if self.renamed > 0 {
            parts.push(tr!("{n} umbenannt", n = self.renamed));
        }
        if self.removed > 0 {
            parts.push(tr!("{n} nach {dir} verschoben", n = self.removed, dir = REMOVED_DIR));
        }
        if self.purged > 0 {
            parts.push(tr!("{n} endgültig gelöscht", n = self.purged));
        }
        if self.verified > 0 {
            parts.push(tr!("{n} geprüft", n = self.verified));
        }
        if self.repaired > 0 {
            parts.push(tr!("{n} repariert", n = self.repaired));
        }
        if !self.db_backup.is_empty() {
            parts.push(tr!("Library-DB gesichert").into());
        }
        if !self.errors.is_empty() {
            parts.push(tr!("{n} Fehler", n = self.errors.len()));
        }
        if let Some(r) = &self.interrupted {
            parts.push(tr!("NICHT FERTIG: {r}", r = fotocore::i18n::t(r)));
        } else if self.cancelled {
            parts.push(tr!("abgebrochen").into());
        }
        let p = pending_text(self.pending_files as u64, self.pending_bytes);
        if !p.is_empty() {
            parts.push(p);
        }
        parts.join(", ")
    }

    /// Gab es etwas, das eine Benachrichtigung wert ist?
    pub fn noteworthy(&self) -> bool {
        self.copied + self.renamed + self.removed + self.repaired > 0
            || !self.errors.is_empty()
            || self.removal_blocked.is_some()
            || self.interrupted.is_some()
    }
}

pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    /// Solange gesetzt, pausiert das Backup (z. B. während eines SD-Syncs).
    pub pause: &'a AtomicBool,
    pub progress: &'a mut dyn FnMut(&str),
    /// Datenrate der Platte (vom Lauf gefüllt, vom Dienst live gelesen).
    pub meter: &'a Meter,
    /// Ausgeblendete Ordner/Alben (None = aus der Library lesen)
    pub hidden: Option<fotocore::hidden::Hidden>,
    /// Library-Datenbank, die mitgesichert wird, wenn der Job das will (None = keine, z. B. in Tests).
    pub library: Option<PathBuf>,
}

/// Misst, wie schnell auf die Backup-Platte geschrieben und von ihr gelesen wird.
/// Gezählt wird nur die Zeit für Schreiben + Leeren des Caches bzw. das ungepufferte
/// Zurücklesen – das Lesen aus dem Katalog geht nicht ein.
#[derive(Default)]
pub struct Meter {
    write_bytes: AtomicU64,
    write_ns: AtomicU64,
    verify_bytes: AtomicU64,
    verify_ns: AtomicU64,
    /// Anbindung der Platte (vom Dienst vor dem Lauf ermittelt).
    pub link: Mutex<Option<crate::drive_link::Link>>,
}

fn mb_s(bytes: u64, ns: u64) -> Option<f64> {
    (bytes >= 32_000_000 && ns > 0).then(|| bytes as f64 / 1e6 / (ns as f64 / 1e9))
}

impl Meter {
    fn add_write(&self, bytes: u64, t: Duration) {
        self.write_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.write_ns.fetch_add(t.as_nanos() as u64, Ordering::Relaxed);
    }

    fn add_verify(&self, bytes: u64, t: Duration) {
        self.verify_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.verify_ns.fetch_add(t.as_nanos() as u64, Ordering::Relaxed);
    }

    pub fn written(&self) -> u64 {
        self.write_bytes.load(Ordering::Relaxed)
    }

    /// Mittlere Schreibrate in MB/s (None = noch zu wenig Daten).
    pub fn write_mb_s(&self) -> Option<f64> {
        mb_s(self.write_bytes.load(Ordering::Relaxed), self.write_ns.load(Ordering::Relaxed))
    }

    /// Mittlere Leserate beim Prüfen in MB/s.
    pub fn verify_mb_s(&self) -> Option<f64> {
        mb_s(self.verify_bytes.load(Ordering::Relaxed), self.verify_ns.load(Ordering::Relaxed))
    }

    pub fn link(&self) -> Option<crate::drive_link::Link> {
        self.link.lock().ok().and_then(|l| l.clone())
    }

    /// Hinweis, wenn Verbindung oder Datenrate nicht zur Platte passen.
    pub fn warning(&self) -> Option<String> {
        let link = self.link();
        if let Some(p) = link.as_ref().and_then(|l| l.problem()) {
            return Some(p);
        }
        crate::drive_link::assess_rate(link.as_ref(), self.write_mb_s().unwrap_or(0.0), self.written())
    }
}

/// „Schreiben 412 MB/s · Prüfen 780 MB/s“ (leer, wenn nichts gemessen).
pub fn throughput_text(write_mb_s: f64, verify_mb_s: f64) -> String {
    let mut parts = Vec::new();
    if write_mb_s > 0.0 {
        parts.push(tr!("Schreiben {mb} MB/s", mb = format!("{write_mb_s:.0}")));
    }
    if verify_mb_s > 0.0 {
        parts.push(tr!("Prüfen {mb} MB/s", mb = format!("{verify_mb_s:.0}")));
    }
    parts.join(" · ")
}

impl Control<'_> {
    fn checkpoint(&self) -> Result<()> {
        while self.pause.load(Ordering::SeqCst) && !self.cancel.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(500));
        }
        if self.cancel.load(Ordering::SeqCst) {
            bail!("abgebrochen");
        }
        Ok(())
    }
}

struct SrcFile {
    /// Pfad im Ziel (bei weiteren Ordnern mit `_Weitere Ordner\…` davor)
    rel: String,
    /// Datei in der Quelle
    abs: PathBuf,
    size: u64,
    mtime: i64,
}

fn skip_name(name: &str) -> bool {
    let l = name.to_lowercase();
    l.ends_with(PART_SUFFIX) || l == "thumbs.db" || l == ".ds_store" || l == DRIVE_MARKER || l == INDEX_COPY
}

/// Durchläuft die Quelle. Gibt die Dateien und die Zahl der Lesefehler zurück.
/// Ausgeblendete Ordner und Aufnahmen ausgeblendeter statischer Alben (`hidden`) werden übergangen.
/// `prefix` steht vor den Pfaden im Ziel (leer für die Quelle, sonst `_Weitere Ordner\…`).
fn walk(root: &Path, prefix: &str, hidden: &fotocore::hidden::Hidden) -> (HashMap<String, SrcFile>, usize) {
    let mut out = HashMap::new();
    let mut errors = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if hidden.folder_hidden(&dir) {
            continue;
        }
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                log::warn!("Backup: {} nicht lesbar: {e}", dir.display());
                errors += 1;
                continue;
            }
        };
        for entry in rd {
            let Ok(entry) = entry else {
                errors += 1;
                continue;
            };
            let Ok(md) = entry.metadata() else {
                errors += 1;
                continue;
            };
            let path = entry.path();
            if md.is_dir() {
                // Vorschauen ausgeblendeter Aufnahmen (siehe `fotocore::preview`) nicht sichern
                if entry.file_name() != fotocore::preview::PRIVATE_DIR {
                    stack.push(path);
                }
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if skip_name(&name) || hidden.file_hidden(&path) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else { continue };
            let rel = if prefix.is_empty() {
                rel.to_string_lossy().to_string()
            } else {
                format!("{prefix}{}{}", std::path::MAIN_SEPARATOR, rel.to_string_lossy())
            };
            out.insert(rel.to_lowercase(), SrcFile { rel, abs: path, size: md.len(), mtime: mtime_of(&md) });
        }
    }
    (out, errors)
}

#[cfg(windows)]
fn move_file(from: &Path, to: &Path, replace: bool) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = MOVEFILE_WRITE_THROUGH | if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), flags) } == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("{} → {}", from.display(), to.display()));
    }
    Ok(())
}

/// macOS/Linux: `rename` ersetzt immer; ohne `replace` vorher prüfen.
#[cfg(not(windows))]
fn move_file(from: &Path, to: &Path, replace: bool) -> Result<()> {
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    if !replace && to.exists() {
        bail!("{} existiert bereits", to.display());
    }
    std::fs::rename(from, to).with_context(|| format!("{} → {}", from.display(), to.display()))?;
    if let Some(d) = to.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Kopiert `src` nach `dest` (ersetzt eine vorhandene Datei erst nach
/// erfolgreicher Verifikation). Gibt den Hash zurück.
fn copy_verified(src: &Path, dest: &Path, ctl: &Control) -> Result<String> {
    let dir = dest.parent().context("Ziel ohne Ordner")?;
    std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let tmp = dir.join(format!(".{}{PART_SUFFIX}", dest.file_name().unwrap().to_string_lossy()));
    let res = (|| -> Result<String> {
        let mut input = File::open(src).with_context(|| format!("{} öffnen", src.display()))?;
        let md = input.metadata()?;
        let mut out = File::create(&tmp).with_context(|| format!("{} anlegen", tmp.display()))?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        let mut write_time = Duration::ZERO;
        loop {
            ctl.checkpoint()?;
            let n = input.read(&mut buf).with_context(|| format!("{} lesen", src.display()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            let t = Instant::now();
            out.write_all(&buf[..n]).with_context(|| format!("{} schreiben", tmp.display()))?;
            write_time += t.elapsed();
            done += n as u64;
        }
        if done != md.len() {
            bail!("{} hat sich während des Kopierens verändert", src.display());
        }
        let t = Instant::now();
        out.sync_all()?;
        ctl.meter.add_write(done, write_time + t.elapsed());
        let mut times = std::fs::FileTimes::new();
        if let Ok(t) = md.modified() {
            times = times.set_modified(t);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            if let Ok(t) = md.created() {
                times = times.set_created(t);
            }
        }
        let _ = out.set_times(times);
        out.sync_all()?;
        drop(out);
        let hash = hasher.finalize();
        let t = Instant::now();
        let back = hash_file(&tmp, true)?;
        ctl.meter.add_verify(done, t.elapsed());
        if back != hash {
            bail!("Verifikation fehlgeschlagen: {}", dest.display());
        }
        move_file(&tmp, dest, true)?;
        Ok(hash.to_hex().to_string())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn day_stamp() -> String {
    chrono::Local::now().format("%Y%m%d").to_string()
}

/// Entfernt leere Ordner unterhalb von `root` (rekursiv, `root` selbst bleibt).
fn remove_empty_dirs(root: &Path) {
    fn rec(dir: &Path, root: &Path) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        let mut empty = true;
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if !rec(&p, root) {
                    empty = false;
                }
            } else {
                empty = false;
            }
        }
        if empty && dir != root {
            std::fs::remove_dir(dir).is_ok()
        } else {
            false
        }
    }
    rec(root, root);
}

/// Führt einen Backup-Lauf für ein Quelle/Ziel-Paar aus.
pub fn run(pair: &BackupPair, drive_root: &str, idx: &Index, ctl: &mut Control) -> Result<Stats> {
    let started = now();
    let mut st = Stats::default();
    let _ = idx.mark_open(&pair.id, started);
    let result = run_inner(pair, drive_root, idx, ctl, &mut st);
    if let Err(e) = &result {
        if ctl.cancel.load(Ordering::SeqCst) {
            st.cancelled = true;
            st.interrupted = Some(REASON_CANCELLED.into());
        } else if let Some(i) = e.downcast_ref::<Interrupted>() {
            st.interrupted = Some(i.0.clone());
        } else {
            st.errors.push(format!("{e:#}"));
            st.interrupted = Some(REASON_ERROR.into());
        }
    }
    // Library-Datenbank mitsichern (auch nach Fehlern einzelner Dateien, nicht nach Abbruch
    // oder wenn die Platte weg ist)
    let target = Path::new(drive_root).join(&pair.target_folder);
    let mut db_result: Option<(i64, String, String)> = None;
    if let Some(lib) = ctl.library.as_ref().filter(|_| pair.library_db)
        && !st.cancelled
        && !st.drive_lost()
        && target.is_dir()
    {
        // Unveränderte Library nicht noch einmal ablegen (sonst verdrängen gleiche Stände die älteren)
        let last = idx.run_info(&pair.id);
        let unchanged = last.db_backup_error.is_empty()
            && !fotocore::library_backup::changed_since(lib, last.db_backup_at)
            && !fotocore::library_backup::list_copies(&target).is_empty();
        if !unchanged {
            (ctl.progress)(tr!("Sichere Library-Datenbank …"));
            let at = now();
            match fotocore::library_backup::backup_library(lib, &target, pair.library_db_keep) {
                Ok(r) => {
                    log::info!(
                        "Backup „{}“: Library-Datenbank gesichert nach {} ({} ausgeblendete Einträge entfernt, {} alte Stände gelöscht)",
                        pair.name,
                        r.path.display(),
                        r.hidden_rows,
                        r.pruned
                    );
                    st.db_backup = r.text();
                    db_result = Some((at, st.db_backup.clone(), String::new()));
                }
                Err(e) => {
                    let msg = tr!("Library-Datenbank sichern: {e}", e = format!("{e:#}"));
                    st.errors.push(msg.clone());
                    db_result = Some((at, String::new(), msg));
                }
            }
        }
    }
    st.write_mb_s = ctl.meter.write_mb_s().unwrap_or(0.0);
    st.verify_mb_s = ctl.meter.verify_mb_s().unwrap_or(0.0);
    st.link = ctl.meter.link().map(|l| l.text()).unwrap_or_default();
    st.speed_warning = ctl.meter.warning();
    if let Some(w) = &st.speed_warning {
        log::warn!("Backup „{}“: {w}", pair.name);
    }
    let ended = now();
    let _ = idx.set_run(&pair.id, started, ended, &st);
    if let Some((at, text, err)) = &db_result
        && let Err(e) = idx.set_db_backup(&pair.id, *at, text, err)
    {
        log::warn!("Backup-Index: {e:#}");
    }
    if let Err(e) = idx.add_history(&pair.id, started, ended, &st) {
        log::warn!("Backup-Verlauf: {e:#}");
    }
    // Kopie des Index auf die Platte (auch nach Fehlern, solange die Platte da ist)
    if target.is_dir() {
        let dest = target.join(INDEX_COPY);
        let tmp = target.join(format!("{INDEX_COPY}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        match idx.conn.execute("VACUUM INTO ?1", [tmp.to_string_lossy()]) {
            Ok(_) => {
                if let Err(e) = move_file(&tmp, &dest, true) {
                    log::warn!("Index-Kopie: {e:#}");
                }
            }
            Err(e) => log::warn!("Index-Kopie: {e}"),
        }
    }
    log::info!("Backup „{}“: {}", pair.name, st.summary());
    for e in &st.errors {
        log::warn!("Backup „{}“: {e}", pair.name);
    }
    Ok(st)
}

/// Datei in der Quelle zu einem Pfad im Ziel (Quelle oder einer der weiteren Ordner).
fn source_of(roots: &[(String, PathBuf)], rel: &str) -> PathBuf {
    let l = rel.to_lowercase();
    for (prefix, root) in roots.iter().filter(|(p, _)| !p.is_empty()) {
        let p = format!("{}{}", prefix.to_lowercase(), std::path::MAIN_SEPARATOR);
        if l.starts_with(&p) {
            return root.join(&rel[p.len()..]);
        }
    }
    roots.first().map(|(_, r)| r.join(rel)).unwrap_or_else(|| PathBuf::from(rel))
}

fn run_inner(pair: &BackupPair, drive_root: &str, idx: &Index, ctl: &mut Control, st: &mut Stats) -> Result<()> {
    let roots = pair.roots();
    let Some((_, src_root)) = roots.first().filter(|(p, _)| p.is_empty()).cloned() else {
        bail!("Keine Quelle angegeben");
    };
    if !src_root.is_dir() {
        bail!("Quelle {} ist nicht erreichbar", src_root.display());
    }
    let tgt_root = Path::new(drive_root).join(&pair.target_folder);
    std::fs::create_dir_all(&tgt_root).with_context(|| format!("{} anlegen", tgt_root.display()))?;
    let removed_root = tgt_root.join(REMOVED_DIR);

    (ctl.progress)(tr!("Durchsuche Katalog …"));
    // Ausgeblendete Ordner und Alben kommen nie aufs Backup (bereits gesicherte Kopien gelten
    // damit als entfernt und wandern wie gelöschte Dateien nach `_entfernt`)
    let hidden = ctl.hidden.clone().unwrap_or_else(fotocore::hidden::Hidden::load_default);
    let (files, mut walk_errors) = walk(&src_root, "", &hidden);
    // Der Papierkorb-Ordner liegt im Ziel, nie in der Quelle – trotzdem ausschließen,
    // falls Quelle und Ziel verschachtelt sind. Ebenso den Ordner der weiteren Ordner.
    let reserved = [REMOVED_DIR, EXTRA_DIR, fotocore::library_backup::DB_DIR].map(|d| format!("{}{}", d.to_lowercase(), std::path::MAIN_SEPARATOR));
    let mut files: HashMap<String, SrcFile> = files.into_iter().filter(|(k, _)| !reserved.iter().any(|r| k.starts_with(r.as_str()))).collect();
    // Weitere Ordner des Jobs. Nicht erreichbare zählen als Lesefehler: Dann wird nichts
    // entfernt, ihre gesicherten Dateien bleiben.
    for (prefix, root) in roots.iter().skip(1) {
        if fotocore::sync_config::within(root, &tgt_root) || fotocore::sync_config::within(&tgt_root, root) {
            st.errors.push(tr!("Ordner {path} liegt im Backup-Ziel – übersprungen", path = root.display()));
            continue;
        }
        if !root.is_dir() {
            walk_errors += 1;
            st.errors.push(tr!("Ordner {path} ist nicht erreichbar – seine Dateien bleiben im Backup", path = root.display()));
            continue;
        }
        (ctl.progress)(&tr!("Durchsuche {path} …", path = root.display()));
        let (more, errs) = walk(root, prefix, &hidden);
        walk_errors += errs;
        files.extend(more);
    }
    st.source_files = files.len();
    st.source_bytes = files.values().map(|f| f.size).sum();
    let mut entries = idx.load_ok(&pair.id)?;

    // Klassifizieren
    let mut new_or_changed: Vec<&SrcFile> = Vec::new();
    let mut unchanged: Vec<&SrcFile> = Vec::new();
    for (k, f) in &files {
        match entries.get(k) {
            Some(e) if e.size == f.size && e.mtime == f.mtime => unchanged.push(f),
            _ => new_or_changed.push(f),
        }
    }
    let mut missing: HashMap<String, Entry> = entries.iter().filter(|(k, _)| !files.contains_key(*k)).map(|(k, e)| (k.clone(), e.clone())).collect();
    new_or_changed.sort_by(|a, b| a.rel.cmp(&b.rel));

    // Umbenennungen: neue Datei mit gleicher Größe + Prüfsumme wie eine fehlende
    let mut by_size: HashMap<u64, Vec<String>> = HashMap::new();
    for (k, e) in &missing {
        by_size.entry(e.size).or_default().push(k.clone());
    }
    let mut remaining: Vec<&SrcFile> = Vec::new();
    for f in new_or_changed {
        let is_new = !entries.contains_key(&f.rel.to_lowercase());
        let cands = if is_new { by_size.get(&f.size).cloned().unwrap_or_default() } else { vec![] };
        let mut handled = false;
        if !cands.is_empty() {
            ctl.checkpoint()?;
            let h = hash_file(&f.abs, false)?.to_hex().to_string();
            if let Some(k) = cands.iter().find(|k| missing.get(*k).map(|e| e.hash == h).unwrap_or(false)).cloned() {
                let old = missing.remove(&k).unwrap();
                let from = tgt_root.join(&old.rel);
                let to = tgt_root.join(&f.rel);
                if from.is_file() && !to.exists() && move_file(&from, &to, false).is_ok() {
                    idx.conn.execute("DELETE FROM entries WHERE pair = ?1 AND rel = ?2 AND state = 'ok'", params![pair.id, old.rel])?;
                    idx.upsert(&pair.id, &f.rel, f.size, f.mtime, &h)?;
                    entries.remove(&k);
                    st.renamed += 1;
                    handled = true;
                } else {
                    missing.insert(k, old); // nicht umbenennbar -> später normal behandeln
                }
            }
        }
        if !handled {
            remaining.push(f);
        }
    }

    // Unveränderte: auf dem Backup vorhanden und gleich groß?
    for f in &unchanged {
        let t = tgt_root.join(&f.rel);
        let ok = std::fs::metadata(&t).map(|m| m.len() == f.size).unwrap_or(false);
        if !ok {
            remaining.push(f);
        }
    }
    // Fehlt plötzlich „alles“, ist meist die Platte weg – nicht als fehlend werten.
    check_drive(&tgt_root, drive_root)?;

    // Kopieren
    let total_bytes: u64 = remaining.iter().map(|f| f.size).sum();
    let mut done_bytes = 0u64;
    let n = remaining.len();
    let mut in_a_row = 0usize;
    for (i, f) in remaining.iter().enumerate() {
        if let Err(e) = ctl.checkpoint() {
            st.pending_files = n - i;
            st.pending_bytes = total_bytes - done_bytes;
            return Err(e);
        }
        // backup_ui::live_progress liest den Fortschritt aus diesem Text
        (ctl.progress)(&tr!(
            "Sichere {i} / {n} · {done} / {total}",
            i = i + 1,
            n,
            done = crate::system::format_bytes(done_bytes),
            total = crate::system::format_bytes(total_bytes)
        ));
        let src = f.abs.clone();
        match copy_verified(&src, &tgt_root.join(&f.rel), ctl) {
            Ok(h) => {
                idx.upsert(&pair.id, &f.rel, f.size, f.mtime, &h)?;
                st.copied += 1;
                st.copied_bytes += f.size;
                in_a_row = 0;
            }
            Err(e) => {
                // Nur Fehler beim Schreiben zählen (verschwundene Quelldatei, z. B. umbenannter Ordner, nicht)
                if src.is_file() {
                    in_a_row += 1;
                }
                let stop = if ctl.cancel.load(Ordering::SeqCst) {
                    Some(e)
                } else if let Err(lost) = check_drive(&tgt_root, drive_root) {
                    Some(lost)
                } else if in_a_row >= MAX_ERRORS_IN_A_ROW {
                    st.errors.push(format!("{}: {e:#}", f.rel));
                    Some(
                        Interrupted(tr!(
                            "Platte {drive} reagiert nicht mehr ({n} Fehler in Folge)",
                            drive = drive_root.trim_end_matches('\\'),
                            n = in_a_row
                        ))
                        .into(),
                    )
                } else {
                    st.errors.push(format!("{}: {e:#}", f.rel));
                    None
                };
                if let Some(err) = stop {
                    st.pending_files = n - i;
                    st.pending_bytes = total_bytes - done_bytes;
                    return Err(err);
                }
            }
        }
        done_bytes += f.size;
    }

    // Entfernen (mit Schutz gegen Fehlalarme)
    check_drive(&tgt_root, drive_root)?;
    if !missing.is_empty() {
        // Dateien aus weiteren Ordnern, die nicht mehr zum Job gehören, wurden bewusst
        // abgewählt – sie zählen nicht zur Schutzgrenze.
        let extra = format!("{}{}", EXTRA_DIR.to_lowercase(), std::path::MAIN_SEPARATOR);
        let current: Vec<String> =
            roots.iter().skip(1).map(|(p, _)| format!("{}{}", p.to_lowercase(), std::path::MAIN_SEPARATOR)).collect();
        let deselected = |k: &str| k.starts_with(&extra) && !current.iter().any(|c| k.starts_with(c.as_str()));
        let unexpected = missing.keys().filter(|k| !deselected(k)).count();
        let pct = unexpected as f64 * 100.0 / entries.len().max(1) as f64;
        if walk_errors > 0 {
            st.removal_blocked = Some(tr!("{n} Ordner im Katalog waren nicht lesbar – nichts entfernt", n = walk_errors));
        } else if entries.len() >= 20 && pct > pair.max_removal_percent as f64 {
            st.removal_blocked = Some(tr!(
                "{n} Dateien ({pct} %) fehlen im Katalog – mehr als {max} %, daher nichts entfernt. Ist der Katalog vollständig?",
                n = unexpected,
                pct = format!("{pct:.0}"),
                max = pair.max_removal_percent
            ));
        } else {
            let day = day_stamp();
            for e in missing.values() {
                ctl.checkpoint()?;
                let from = tgt_root.join(&e.rel);
                let rel_removed = format!("{REMOVED_DIR}\\{day}\\{}", e.rel);
                let to = tgt_root.join(&rel_removed);
                let moved = if from.is_file() {
                    let mut dest = to.clone();
                    let mut k = 1;
                    while dest.exists() {
                        dest = PathBuf::from(format!("{}.{k}", to.display()));
                        k += 1;
                    }
                    match move_file(&from, &dest, false) {
                        Ok(()) => Some(dest.strip_prefix(&tgt_root).unwrap().to_string_lossy().to_string()),
                        Err(err) => {
                            check_drive(&tgt_root, drive_root)?;
                            st.errors.push(format!("{}: {err:#}", e.rel));
                            continue;
                        }
                    }
                } else {
                    None
                };
                idx.conn.execute(
                    "DELETE FROM entries WHERE pair = ?1 AND rel = ?2 AND state = 'removed'",
                    params![pair.id, e.rel],
                )?;
                idx.conn.execute(
                    "UPDATE entries SET state = 'removed', removed_at = ?3, removed_path = ?4 WHERE pair = ?1 AND rel = ?2 AND state = 'ok'",
                    params![pair.id, e.rel, now(), moved],
                )?;
                st.removed += 1;
            }
        }
    }

    // Endgültig löschen nach Wartefrist
    let limit = now() - pair.grace_days as i64 * 86_400;
    let expired: Vec<(String, Option<String>)> = {
        let mut q = idx.conn.prepare("SELECT rel, removed_path FROM entries WHERE pair = ?1 AND state = 'removed' AND removed_at < ?2")?;
        let rows = q.query_map(params![pair.id, limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    for (rel, path) in expired {
        if let Some(p) = path {
            let full = tgt_root.join(&p);
            if full.exists() {
                if let Err(e) = std::fs::remove_file(&full) {
                    st.errors.push(format!("{p}: {e}"));
                    continue;
                }
            }
        }
        idx.conn.execute("DELETE FROM entries WHERE pair = ?1 AND rel = ?2 AND state = 'removed'", params![pair.id, rel])?;
        st.purged += 1;
    }
    if removed_root.is_dir() {
        remove_empty_dirs(&removed_root);
        let _ = std::fs::remove_dir(&removed_root);
    }

    // Prüflauf
    let total: i64 = idx.conn.query_row("SELECT COUNT(*) FROM entries WHERE pair = ?1 AND state = 'ok'", [&pair.id], |r| r.get(0))?;
    let runs_per_period = (pair.scrub_days.max(1) as f64 * 24.0 / pair.interval_hours.max(1) as f64).max(1.0);
    let budget = ((total as f64 / runs_per_period).ceil() as i64).max(20);
    let overdue = now() - pair.scrub_days as i64 * 86_400;
    let to_check: Vec<Entry> = {
        let mut q = idx.conn.prepare(
            "SELECT rel, size, mtime, hash FROM entries WHERE pair = ?1 AND state = 'ok'
             ORDER BY (verified < ?2) DESC, verified ASC LIMIT ?3",
        )?;
        let rows = q.query_map(params![pair.id, overdue, budget], |r| {
            Ok(Entry { rel: r.get(0)?, size: r.get::<_, i64>(1)? as u64, mtime: r.get(2)?, hash: r.get(3)? })
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let recent = now() - 3600;
    for (i, e) in to_check.iter().enumerate() {
        ctl.checkpoint()?;
        // gerade erst gesicherte Dateien nicht gleich erneut lesen
        let verified: i64 = idx
            .conn
            .query_row("SELECT verified FROM entries WHERE pair = ?1 AND rel = ?2 AND state = 'ok'", params![pair.id, e.rel], |r| r.get(0))
            .unwrap_or(0);
        if verified > recent {
            continue;
        }
        (ctl.progress)(&tr!("Prüfe Backup {i} / {n}", i = i + 1, n = to_check.len()));
        let t = tgt_root.join(&e.rel);
        let started = Instant::now();
        let good = hash_file(&t, true).map(|h| h.to_hex().to_string() == e.hash).unwrap_or(false);
        if good {
            ctl.meter.add_verify(e.size, started.elapsed());
        }
        st.verified += 1;
        if good {
            idx.conn.execute(
                "UPDATE entries SET verified = ?3 WHERE pair = ?1 AND rel = ?2 AND state = 'ok'",
                params![pair.id, e.rel, now()],
            )?;
            continue;
        }
        // Nicht lesbar, weil die Platte weg ist? Dann ist nichts beschädigt.
        check_drive(&tgt_root, drive_root)?;
        // Defekt oder fehlend: aus der Quelle reparieren, wenn diese unverändert ist
        let src = source_of(&roots, &e.rel);
        let src_same = std::fs::metadata(&src).map(|m| m.len() == e.size && mtime_of(&m) == e.mtime).unwrap_or(false);
        if src_same {
            match copy_verified(&src, &t, ctl) {
                Ok(h) => {
                    idx.upsert(&pair.id, &e.rel, e.size, e.mtime, &h)?;
                    st.repaired += 1;
                    st.errors.push(tr!("{file}: Backup war beschädigt und wurde repariert", file = &e.rel));
                }
                Err(err) => st.errors.push(tr!("{file}: Backup beschädigt, Reparatur fehlgeschlagen: {e}", file = &e.rel, e = format!("{err:#}"))),
            }
        } else {
            st.errors.push(tr!("{file}: Backup beschädigt und Quelle verändert – wird beim nächsten Lauf neu gesichert", file = &e.rel));
            idx.conn.execute("UPDATE entries SET size = -1 WHERE pair = ?1 AND rel = ?2 AND state = 'ok'", params![pair.id, e.rel])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        base: PathBuf,
        src: PathBuf,
        drive: PathBuf,
        pair: BackupPair,
        idx: Index,
    }

    fn env(name: &str) -> Env {
        let base = std::env::temp_dir().join(format!("fotosync-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("katalog");
        let drive = base.join("platte");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&drive).unwrap();
        let pair = BackupPair {
            id: "p1".into(),
            name: "Test".into(),
            source: src.display().to_string(),
            drive_id: "d1".into(),
            target_folder: "FotoBackup\\Catalog".into(),
            ..BackupPair::default()
        };
        let idx = Index::open(&base.join("idx.sqlite")).unwrap();
        Env { base, src, drive, pair, idx }
    }

    fn put(p: &Path, content: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn go(e: &Env) -> Stats {
        let cancel = AtomicBool::new(false);
        let pause = AtomicBool::new(false);
        let mut prog = |_: &str| {};
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: None };
        run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap()
    }

    fn tgt(e: &Env, rel: &str) -> PathBuf {
        e.drive.join("FotoBackup\\Catalog").join(rel)
    }

    #[test]
    fn hidden_folders_and_albums_are_not_backed_up() {
        let e = env("hidden");
        let day = e.src.join("2026\\12\\20261206");
        let aus = e.src.join("Privat");
        put(&day.join("A.RAF"), b"a");
        put(&day.join("B.RAF"), b"b");
        put(&day.join("B.JPG.xmp"), b"x");
        put(&aus.join("Sub\\C.RAF"), b"c");
        // eigene Library nur für den Test
        let lib = fotocore::library::Library::open(&e.base.join("lib.sqlite")).unwrap();
        // Ausblende-Markierungen direkt in der Datenbank
        lib.conn.execute("INSERT INTO secret_folders (path, added) VALUES (?1, 'x')", [aus.to_string_lossy()]).unwrap();
        let al = fotocore::album::create(&lib.conn, "Privat", None).unwrap();
        fotocore::album::add_items(&lib.conn, al, &[(day.to_string_lossy().to_string(), "B".into())]).unwrap();
        lib.conn.execute("UPDATE albums SET secret = 1 WHERE id = ?1", [al]).unwrap();
        let hidden = fotocore::hidden::Hidden::load(&lib.conn).unwrap();

        let cancel = AtomicBool::new(false);
        let pause = AtomicBool::new(false);
        let mut prog = |_: &str| {};
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(hidden), library: None };
        let s = run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap();
        assert_eq!((s.copied, s.errors.len()), (1, 0), "{s:?}");
        assert!(tgt(&e, "2026\\12\\20261206\\A.RAF").exists());
        assert!(!tgt(&e, "2026\\12\\20261206\\B.RAF").exists());
        assert!(!tgt(&e, "2026\\12\\20261206\\B.JPG.xmp").exists());
        assert!(!tgt(&e, "Privat").exists());
        drop(lib);
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn library_db_is_backed_up_without_hidden() {
        let mut e = env("libdb");
        let day = e.src.join("2026\\12\\20261206");
        put(&day.join("A.RAF"), b"a");
        // eigene Library nur für den Test, mit einem ausgeblendeten Ordner
        let lib_path = e.base.join("lib.sqlite");
        let lib = fotocore::library::Library::open(&lib_path).unwrap();
        lib.conn.execute("INSERT INTO secret_folders (path, added) VALUES (?1, 'x')", [e.src.join("Privat").to_string_lossy()]).unwrap();
        e.pair.library_db_keep = 2;
        // Änderungszeiten zählen sekundengenau: Library eine Sekunde vor dem Lauf zuletzt geändert
        std::thread::sleep(Duration::from_millis(1100));
        let run_with_lib = |e: &Env| {
            let cancel = AtomicBool::new(false);
            let pause = AtomicBool::new(false);
            let mut prog = |_: &str| {};
            let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: Some(lib_path.clone()) };
            run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap()
        };
        let s = run_with_lib(&e);
        assert!(s.errors.is_empty(), "{s:?}");
        assert!(s.db_backup.starts_with("library-"), "{s:?}");
        assert!(s.summary().contains("Library-DB gesichert"));
        let target = e.drive.join("FotoBackup\\Catalog");
        let copies = fotocore::library_backup::list_copies(&target);
        assert_eq!(copies.len(), 1);
        let c = Connection::open(&copies[0].path).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM secret_folders", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        drop(c);
        let info = e.idx.run_info("p1");
        assert!(info.db_backup_at > 0 && info.db_backup == s.db_backup && info.db_backup_error.is_empty(), "{info:?}");
        // `_fotoSync` ist kein Teil des Katalogs: der Ordner im Ziel bleibt, nichts wird entfernt
        // (Zeitvergleich sekundengenau: eine Sekunde Abstand)
        std::thread::sleep(Duration::from_millis(1100));
        let s = run_with_lib(&e);
        assert_eq!((s.copied, s.removed), (0, 0), "{s:?}");
        assert!(s.db_backup.is_empty(), "Library unverändert – keine neue Kopie");
        assert_eq!(fotocore::library_backup::list_copies(&target).len(), 1);
        // ausgeschaltet: keine Sicherung
        e.pair.library_db = false;
        std::thread::sleep(Duration::from_millis(1100));
        lib.conn.execute_batch("CREATE TABLE x (a); INSERT INTO x VALUES (1);").unwrap();
        let s = run_with_lib(&e);
        assert!(s.db_backup.is_empty());
        drop(lib);
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn full_lifecycle() {
        let mut e = env("life");
        for i in 0..30 {
            put(&e.src.join(format!("2026\\12\\20261206\\IMG_{i:03}.RAF")), format!("raw{i}").repeat(1000).as_bytes());
        }
        put(&e.src.join("2026\\12\\20261206\\IMG_000.xmp"), b"<xmp rating=1/>");

        // 1. Erstsicherung
        let s = go(&e);
        assert_eq!((s.copied, s.errors.len()), (31, 0), "{s:?}");
        assert_eq!(std::fs::read(tgt(&e, "2026\\12\\20261206\\IMG_005.RAF")).unwrap(), "raw5".repeat(1000).as_bytes());
        assert!(tgt(&e, INDEX_COPY).parent().unwrap().join(INDEX_COPY).exists());

        // 2. Nichts geändert -> nichts kopiert
        let s = go(&e);
        assert_eq!(s.copied, 0, "{s:?}");

        // 3. Sidecar geändert -> nur diese Datei
        std::thread::sleep(Duration::from_millis(20));
        put(&e.src.join("2026\\12\\20261206\\IMG_000.xmp"), b"<xmp rating=5/>");
        let s = go(&e);
        assert_eq!(s.copied, 1);
        assert_eq!(std::fs::read(tgt(&e, "2026\\12\\20261206\\IMG_000.xmp")).unwrap(), b"<xmp rating=5/>");

        // 4. Umbenennen im Katalog -> auf dem Backup nur umbenannt
        std::fs::rename(e.src.join("2026\\12\\20261206\\IMG_001.RAF"), e.src.join("2026\\12\\20261206_Markt\\IMG_001.RAF")).unwrap_or_else(|_| {
            std::fs::create_dir_all(e.src.join("2026\\12\\20261206_Markt")).unwrap();
            std::fs::rename(e.src.join("2026\\12\\20261206\\IMG_001.RAF"), e.src.join("2026\\12\\20261206_Markt\\IMG_001.RAF")).unwrap();
        });
        let s = go(&e);
        assert_eq!((s.renamed, s.copied, s.removed), (1, 0, 0), "{s:?}");
        assert!(tgt(&e, "2026\\12\\20261206_Markt\\IMG_001.RAF").exists());
        assert!(!tgt(&e, "2026\\12\\20261206\\IMG_001.RAF").exists());

        // 5. Löschen im Katalog -> _entfernt, nach Wartefrist endgültig
        std::fs::remove_file(e.src.join("2026\\12\\20261206\\IMG_002.RAF")).unwrap();
        let s = go(&e);
        assert_eq!(s.removed, 1, "{s:?}");
        assert!(!tgt(&e, "2026\\12\\20261206\\IMG_002.RAF").exists());
        let removed = e.drive.join("FotoBackup\\Catalog").join(REMOVED_DIR).join(day_stamp()).join("2026\\12\\20261206\\IMG_002.RAF");
        assert!(removed.exists());
        e.pair.grace_days = 0;
        e.idx.conn.execute("UPDATE entries SET removed_at = removed_at - 10", []).unwrap();
        let s = go(&e);
        assert_eq!(s.purged, 1);
        assert!(!removed.exists());
        assert!(!e.drive.join("FotoBackup\\Catalog").join(REMOVED_DIR).exists());

        // 6. Datei auf dem Backup fehlt -> wird wiederhergestellt
        std::fs::remove_file(tgt(&e, "2026\\12\\20261206\\IMG_010.RAF")).unwrap();
        let s = go(&e);
        assert_eq!(s.copied, 1);
        assert!(tgt(&e, "2026\\12\\20261206\\IMG_010.RAF").exists());

        // 7. Bitfehler auf dem Backup -> Prüflauf erkennt und repariert
        put(&tgt(&e, "2026\\12\\20261206\\IMG_011.RAF"), "rawXX".repeat(1000).as_bytes()); // gleiche Größe, anderer Inhalt
        e.idx.conn.execute("UPDATE entries SET verified = 0 WHERE rel LIKE '%IMG_011.RAF'", []).unwrap();
        e.pair.scrub_days = 1;
        let s = go(&e);
        assert!(s.repaired >= 1, "{s:?}");
        assert_eq!(std::fs::read(tgt(&e, "2026\\12\\20261206\\IMG_011.RAF")).unwrap(), "raw11".repeat(1000).as_bytes());

        let h = e.idx.history(Some(&e.pair.id), 100);
        assert!(h.len() >= 5, "Verlauf: {}", h.len());
        assert!(h[0].repaired >= 1, "{:?}", h[0]);
        assert_eq!(e.idx.history(None, 2).len(), 2);

        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn missing_catalog_never_empties_backup() {
        let e = env("safety");
        for i in 0..40 {
            put(&e.src.join(format!("a\\F{i}.JPG")), format!("jpg{i}").as_bytes());
        }
        assert_eq!(go(&e).copied, 40);
        // Großteil des Katalogs "verschwindet" (z. B. falscher Ordner, Platte nicht da)
        for i in 0..30 {
            std::fs::remove_file(e.src.join(format!("a\\F{i}.JPG"))).unwrap();
        }
        let s = go(&e);
        assert_eq!(s.removed, 0);
        assert!(s.removal_blocked.is_some());
        assert!(tgt(&e, "a\\F0.JPG").exists());

        // Quelle komplett nicht erreichbar -> Fehler, nichts angefasst
        std::fs::remove_dir_all(&e.src).unwrap();
        let cancel = AtomicBool::new(false);
        let pause = AtomicBool::new(false);
        let mut prog = |_: &str| {};
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: None };
        let s = run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap();
        assert!(!s.errors.is_empty());
        assert!(tgt(&e, "a\\F0.JPG").exists());
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn drive_lost_interrupts_cleanly() {
        let e = env("lost");
        for i in 0..30 {
            put(&e.src.join(format!("2026\\F{i:02}.RAF")), format!("raw{i}").repeat(100).as_bytes());
        }
        let cancel = AtomicBool::new(false);
        let pause = AtomicBool::new(false);
        let drive = e.drive.clone();
        // Platte „verschwindet“ beim 6. Datei: Ordner weg, an seiner Stelle eine Datei (nichts anlegbar)
        let mut prog = |p: &str| {
            if p.starts_with("Sichere 6 /") {
                std::fs::remove_dir_all(&drive).unwrap();
                std::fs::write(&drive, b"weg").unwrap();
            }
        };
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: None };
        let s = run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap();
        assert_eq!(s.copied, 5, "{s:?}");
        assert!(s.errors.is_empty(), "keine Fehlerflut: {:?}", s.errors);
        assert!(s.interrupted.as_deref().unwrap_or("").contains("getrennt"), "{s:?}");
        assert_eq!(s.pending_files, 25);
        assert!(!s.ok());
        assert!(s.summary().contains("NICHT FERTIG"), "{}", s.summary());

        let info = e.idx.run_info(&e.pair.id);
        assert!(info.incomplete().is_some());
        assert!(info.should_resume());
        assert_eq!(info.pending_files, 25);
        let h = &e.idx.history(Some(&e.pair.id), 1)[0];
        assert!(!h.ok && !h.interrupted.is_empty() && h.pending_files == 25, "{h:?}");

        // Platte wieder da -> Rest wird gesichert, Lauf gilt als fertig
        std::fs::remove_file(&e.drive).unwrap();
        std::fs::create_dir_all(&e.drive).unwrap();
        let s = go(&e);
        assert_eq!(s.copied, 30, "{s:?}"); // Platte war leer (Testersatz), alles neu
        assert!(s.ok());
        let info = e.idx.run_info(&e.pair.id);
        assert!(info.incomplete().is_none(), "{info:?}");
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn killed_run_is_seen_as_incomplete() {
        let e = env("killed");
        e.idx.mark_open(&e.pair.id, now()).unwrap();
        let info = e.idx.run_info(&e.pair.id);
        assert!(info.incomplete().unwrap().contains("nicht beendet"));
        assert!(info.should_resume());
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn user_cancel_is_incomplete_but_not_resumed() {
        let e = env("ucancel");
        put(&e.src.join("x.RAF"), b"abc");
        let cancel = AtomicBool::new(true);
        let pause = AtomicBool::new(false);
        let mut prog = |_: &str| {};
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: None };
        run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap();
        let info = e.idx.run_info(&e.pair.id);
        assert!(info.incomplete().is_some());
        assert!(!info.should_resume());
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn cancel_leaves_no_partial_files() {
        let e = env("cancel");
        put(&e.src.join("x.RAF"), &vec![1u8; 10_000_000]);
        let cancel = AtomicBool::new(true);
        let pause = AtomicBool::new(false);
        let mut prog = |_: &str| {};
        let mut ctl = Control { cancel: &cancel, pause: &pause, progress: &mut prog, meter: &Meter::default(), hidden: Some(Default::default()), library: None };
        let s = run(&e.pair, &e.drive.display().to_string(), &e.idx, &mut ctl).unwrap();
        assert!(s.cancelled);
        assert!(!tgt(&e, "x.RAF").exists());
        assert!(!tgt(&e, &format!(".x.RAF{PART_SUFFIX}")).exists());
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn extra_folders_are_backed_up_and_deselected_ones_removed() {
        let mut e = env("extra");
        let scans = e.base.join("scans");
        let alt = e.base.join("alt");
        for i in 0..25 {
            put(&e.src.join(format!("2026\\IMG_{i:03}.RAF")), format!("k{i}").as_bytes());
        }
        put(&scans.join("1990\\a.jpg"), b"scan-a");
        put(&scans.join("1991\\b.jpg"), b"scan-b");
        put(&alt.join("c.jpg"), b"alt-c");
        e.pair.add_folder(&scans).unwrap();
        e.pair.add_folder(&alt).unwrap();
        // Ordner in der Quelle wird nicht doppelt aufgenommen
        assert!(e.pair.add_folder(&e.src.join("2026")).is_err());
        let s = go(&e);
        assert_eq!((s.copied, s.errors.len()), (28, 0), "{s:?}");
        let pre = fotocore::sync_config::extra_prefix(&scans);
        assert_eq!(std::fs::read(tgt(&e, &format!("{pre}\\1990\\a.jpg"))).unwrap(), b"scan-a");
        assert!(tgt(&e, &format!("{}\\c.jpg", fotocore::sync_config::extra_prefix(&alt))).exists());

        // Geänderte Datei in einem weiteren Ordner wird neu gesichert
        std::thread::sleep(Duration::from_millis(20));
        put(&scans.join("1990\\a.jpg"), b"scan-a2");
        let s = go(&e);
        assert_eq!(s.copied, 1, "{s:?}");
        assert_eq!(std::fs::read(tgt(&e, &format!("{pre}\\1990\\a.jpg"))).unwrap(), b"scan-a2");

        // Nicht erreichbarer weiterer Ordner: Fehler, aber nichts entfernt
        std::fs::rename(&alt, e.base.join("alt-weg")).unwrap();
        let s = go(&e);
        assert_eq!(s.removed, 0, "{s:?}");
        assert!(s.removal_blocked.is_some(), "{s:?}");
        assert!(s.errors.iter().any(|x| x.contains("nicht erreichbar")), "{s:?}");
        std::fs::rename(e.base.join("alt-weg"), &alt).unwrap();

        // Abgewählter Ordner (2 von 28 Dateien = 7 % > 5 %): trotzdem nach _entfernt
        assert!(e.pair.remove_folder(&scans.display().to_string()));
        let s = go(&e);
        assert_eq!((s.removed, s.removal_blocked.is_none()), (2, true), "{s:?}");
        assert!(!tgt(&e, &format!("{pre}\\1990\\a.jpg")).exists());

        // Reparatur aus einem weiteren Ordner (Prüflauf findet die defekte Kopie)
        let c = tgt(&e, &format!("{}\\c.jpg", fotocore::sync_config::extra_prefix(&alt)));
        std::fs::write(&c, b"alt-X").unwrap(); // gleich groß, Inhalt falsch
        e.idx.conn.execute("UPDATE entries SET verified = 0", []).unwrap();
        let s = go(&e);
        assert_eq!(s.repaired, 1, "{s:?}");
        assert_eq!(std::fs::read(&c).unwrap(), b"alt-c");
        let _ = std::fs::remove_dir_all(&e.base);
    }

    /// Prüfung von Hand: liest die Konfiguration unter `APPDATA` (z. B. eine von fotoLib
    /// geänderte Kopie) wie der Dienst und listet je Job, was gesichert würde – ohne zu kopieren.
    /// `APPDATA=<kopie> cargo test -p fotosync config_as_service_sees_it -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn config_as_service_sees_it() {
        let cfg = crate::config::Config::load().unwrap();
        for p in cfg.backups.iter().filter(|p| p.enabled) {
            println!("Job „{}“ (Platte {} / {}{})", p.name, p.drive_label, p.bind_drive_letter, p.target_folder);
            for (prefix, root) in p.roots() {
                let (files, errs) = walk(&root, &prefix, &Default::default());
                let sample = files.values().map(|f| f.rel.clone()).min().unwrap_or_default();
                println!("  {} → {} Dateien, {errs} Lesefehler, z. B. Ziel {}", root.display(), files.len(), sample);
            }
        }
    }
}
