//! Stand der Backups von fotoSync: letzter Lauf je Job (Backup-Index), laufendes Backup
//! (`backup-status.json`), Backup-Platten und Anforderungen an den Dienst.
//!
//! Der Backup-Lauf selbst steckt in fotoSync (`backup.rs`). Hier liegt, was auch fotoLib
//! zum Anzeigen und Anstoßen braucht. Der Dienst prüft die Anforderungsdateien alle paar
//! Sekunden ([`request_backup_now`], [`request_cancel`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// Datei im Hauptverzeichnis einer Backup-Platte mit deren ID.
pub const DRIVE_MARKER: &str = ".fotosync-backup-id";

/// Grund im Verlauf, wenn der Benutzer abgebrochen hat. Wird deutsch gespeichert und
/// verglichen; die Anzeige übersetzt [`RunInfo::incomplete`].
pub const REASON_CANCELLED: &str = crate::tk!("vom Benutzer abgebrochen");
/// Grund im Verlauf, wenn ein Fehler den Lauf beendet hat (Details in den Fehlern).
pub const REASON_ERROR: &str = crate::tk!("Lauf wegen eines Fehlers abgebrochen");

// ---------------------------------------------------------------------------
// Platten
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DriveInfo {
    pub root: String,
    pub label: String,
    pub id: Option<String>,
    pub total: u64,
    pub free: u64,
}

impl DriveInfo {
    /// „W:\ Backup1  (1,2 TB frei von 4,0 TB)“
    pub fn text(&self) -> String {
        let label = if self.label.is_empty() { crate::tr!("Laufwerk").to_string() } else { self.label.clone() };
        let root = self.root.trim_end_matches(['\\', '/']);
        crate::tr!("{root} {label}  ({free} frei von {total})", root, label, free = format_bytes(self.free), total = format_bytes(self.total))
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Alle Festplatten und Wechseldatenträger außer dem Systemlaufwerk.
#[cfg(windows)]
pub fn list_drives() -> Vec<DriveInfo> {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    let mask = unsafe { GetLogicalDrives() };
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_uppercase();
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        if format!("{letter}:") == sys {
            continue;
        }
        let ty = unsafe { GetDriveTypeW(wide(&root).as_ptr()) };
        if ty != 2 && ty != 3 {
            continue; // nur Wechseldatenträger und Festplatten
        }
        let mut name = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                wide(&root).as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 {
            continue; // kein Datenträger eingelegt
        }
        let len = name.iter().position(|&c| c == 0).unwrap_or(0);
        let label = String::from_utf16_lossy(&name[..len]);
        let (mut free, mut total) = (0u64, 0u64);
        unsafe { GetDiskFreeSpaceExW(wide(&root).as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
        out.push(DriveInfo { id: read_drive_marker(&root), root, label, total, free });
    }
    out
}

/// macOS/Linux: eingehängte Datenträger (`/Volumes`, `/media`, `/run/media`).
#[cfg(not(windows))]
pub fn list_drives() -> Vec<DriveInfo> {
    crate::os::mounted_volumes()
        .into_iter()
        .map(|p| {
            let label = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let (total, free) = crate::os::disk_space(&p).unwrap_or((0, 0));
            let root = format!("{}/", p.display());
            DriveInfo { id: read_drive_marker(&root), root, label, total, free }
        })
        .collect()
}

pub fn read_drive_marker(root: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(root).join(DRIVE_MARKER)).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("fotosync-backup-drive-id="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Letzter Lauf (Backup-Index)
// ---------------------------------------------------------------------------

/// `%APPDATA%\fotoSync\backup.sqlite` – Index der gesicherten Dateien und der Läufe.
pub fn index_path() -> PathBuf {
    crate::paths::app_dir().join("backup.sqlite")
}

#[derive(Debug, Clone, Default)]
pub struct RunInfo {
    pub last_start: i64,
    pub last_end: i64,
    pub summary: String,
    pub ok: bool,
    pub files: u64,
    pub bytes: u64,
    pub removed_pending: u64,
    /// Grund, falls der letzte Lauf nicht fertig wurde (leer = fertig).
    pub interrupted: String,
    /// Beim Abbruch noch nicht gesicherte Dateien/Bytes.
    pub pending_files: u64,
    pub pending_bytes: u64,
    /// Beginn eines Laufs, der nie beendet wurde (fotoSync beendet/abgestürzt).
    pub open_start: i64,
    /// Gemessene Datenraten des letzten Laufs (0 = nicht gemessen).
    pub write_mb_s: f64,
    pub verify_mb_s: f64,
    pub link: String,
    pub speed_warning: String,
    /// Letzte gelungene Sicherung der Library-Datenbank (Zeitpunkt, Kurztext; 0/leer = keine).
    pub db_backup_at: i64,
    pub db_backup: String,
    /// Fehler der letzten versuchten DB-Sicherung (leer = gelungen).
    pub db_backup_error: String,
}

impl RunInfo {
    /// Warum das Backup nicht vollständig ist (None = letzter Lauf ist fertig geworden), in
    /// der Oberflächensprache. Nur sinnvoll, wenn gerade kein Lauf aktiv ist.
    pub fn incomplete(&self) -> Option<String> {
        if self.open_start > self.last_start {
            let t = chrono::DateTime::from_timestamp(self.open_start, 0)
                .map(|d| d.with_timezone(&chrono::Local).format(crate::tr!("%d.%m. %H:%M")).to_string())
                .unwrap_or_default();
            return Some(crate::tr!("Lauf vom {t} wurde nicht beendet (fotoSync wurde währenddessen beendet)", t));
        }
        if self.interrupted.is_empty() {
            return None;
        }
        // gespeichert deutsch (z. B. REASON_CANCELLED); bekannte Gründe übersetzt anzeigen
        Some(crate::i18n::t(&self.interrupted).to_string())
    }

    /// Soll der Dienst den Lauf bald von selbst fortsetzen (nicht bei Benutzerabbruch)?
    pub fn should_resume(&self) -> bool {
        self.incomplete().is_some() && self.interrupted != REASON_CANCELLED && self.interrupted != REASON_ERROR
    }

    /// „45 586 Dateien (990,9 GB) noch nicht gesichert“ – leer, wenn unbekannt. Für die
    /// Anzeige, in der Oberflächensprache.
    pub fn pending_text(&self) -> String {
        if self.pending_files == 0 {
            String::new()
        } else {
            crate::trn!(
                self.pending_files,
                "{n} Datei ({size}) noch nicht gesichert",
                "{n} Dateien ({size}) noch nicht gesichert",
                n = crate::count_text(self.pending_files),
                size = format_bytes(self.pending_bytes)
            )
        }
    }
}

/// Wie [`RunInfo::pending_text`], aber immer deutsch: fotoSync speichert den Text in der
/// Zusammenfassung des Laufs (Backup-Index).
pub fn pending_text(files: u64, bytes: u64) -> String {
    if files == 0 { String::new() } else { format!("{files} Dateien ({}) noch nicht gesichert", format_bytes(bytes)) }
}

/// Größe in Dezimal-Einheiten (KB/MB/GB) mit dem Dezimalzeichen der Oberflächensprache.
pub fn format_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{} GB", crate::i18n::decimal(b / 1e9, 1))
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// Letzter Lauf eines Jobs aus dem Backup-Index (Tabellen `runs` und `entries`).
pub fn run_info(conn: &Connection, pair: &str) -> RunInfo {
    let mut info = conn
        .query_row(
            "SELECT last_start, last_end, summary, ok, interrupted, pending_files, pending_bytes, open_start,
                    write_mb_s, verify_mb_s, link, speed_warning FROM runs WHERE pair = ?1",
            [pair],
            |r| {
                Ok(RunInfo {
                    last_start: r.get(0)?,
                    last_end: r.get(1)?,
                    summary: r.get(2)?,
                    ok: r.get::<_, i64>(3)? != 0,
                    interrupted: r.get(4)?,
                    pending_files: r.get::<_, i64>(5)? as u64,
                    pending_bytes: r.get::<_, i64>(6)? as u64,
                    open_start: r.get(7)?,
                    write_mb_s: r.get(8)?,
                    verify_mb_s: r.get(9)?,
                    link: r.get(10)?,
                    speed_warning: r.get(11)?,
                    ..Default::default()
                })
            },
        )
        .unwrap_or_default();
    if let Ok((n, b)) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM entries WHERE pair = ?1 AND state = 'ok'",
        [pair],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ) {
        info.files = n as u64;
        info.bytes = b as u64;
    }
    // Spalten der DB-Sicherung kamen später – ältere Indizes haben sie noch nicht
    if let Ok((at, text, err)) = conn.query_row(
        "SELECT db_backup_at, db_backup, db_backup_error FROM runs WHERE pair = ?1",
        [pair],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
    ) {
        (info.db_backup_at, info.db_backup, info.db_backup_error) = (at, text, err);
    }
    info.removed_pending = conn
        .query_row("SELECT COUNT(*) FROM entries WHERE pair = ?1 AND state = 'removed'", [pair], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as u64;
    info
}

/// Letzte Läufe der Jobs `ids` (nur lesend; ohne Index leer – dann gab es noch keinen Lauf).
pub fn read_run_infos(ids: &[String]) -> Vec<(String, RunInfo)> {
    let path = index_path();
    if !path.exists() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    ids.iter().map(|id| (id.clone(), run_info(&conn, id))).collect()
}

// ---------------------------------------------------------------------------
// Laufendes Backup und Anforderungen an den Dienst
// ---------------------------------------------------------------------------

/// Live-Zustand des laufenden Backups (vom Dienst geschrieben, von den Fenstern gelesen).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Live {
    pub running: bool,
    pub pair: String,
    pub name: String,
    pub drive: String,
    pub started: i64,
    pub updated: i64,
    pub text: String,
    /// Wartet, weil gerade eine SD-Karte synchronisiert wird.
    pub paused: bool,
    /// Ergebnis des letzten Laufs (wenn nicht `running`).
    pub ok: bool,
    /// Anbindung der Platte, z. B. „USB 3.2 Gen 2 (10 Gbit/s)“.
    pub link: String,
    /// Bisher gemessene Datenraten (0 = noch nicht gemessen).
    pub write_mb_s: f64,
    pub verify_mb_s: f64,
    /// Verbindung oder Datenrate passt nicht zur Platte.
    pub speed_warning: String,
}

pub fn live_path() -> PathBuf {
    crate::paths::app_dir().join("backup-status.json")
}

/// Anforderungen aus den Fenstern an den Dienst (Dateien im Konfigurationsordner).
pub fn now_request_path() -> PathBuf {
    crate::paths::app_dir().join("backup-now.request")
}

pub fn cancel_request_path() -> PathBuf {
    crate::paths::app_dir().join("backup-cancel.request")
}

pub fn write_live(l: &Live) {
    let path = live_path();
    let tmp = path.with_extension("json.tmp");
    if let Ok(s) = serde_json::to_string(l)
        && std::fs::write(&tmp, s).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn read_live() -> Option<Live> {
    serde_json::from_str(&std::fs::read_to_string(live_path()).ok()?).ok()
}

/// „Backup jetzt starten“: Der Dienst startet innerhalb weniger Sekunden alle Jobs, deren
/// Platte angeschlossen ist (und liest dabei die Konfiguration neu).
pub fn request_backup_now() -> std::io::Result<()> {
    std::fs::create_dir_all(crate::paths::app_dir())?;
    std::fs::write(now_request_path(), b"now")
}

/// Laufendes Backup abbrechen (wird beim nächsten Lauf fortgesetzt).
pub fn request_cancel() -> std::io::Result<()> {
    std::fs::write(cancel_request_path(), b"cancel")
}
