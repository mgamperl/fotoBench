//! Speicherorte umziehen (Einstellungen → „Pfade und Speicherorte“).
//!
//! * Zielordner prüfen ([`check_target`]): beschreibbar, genug Platz, Warnung bei Netz- und
//!   Wechsellaufwerken, nicht in sich selbst.
//! * Cache, Modelle, Protokolle ([`move_dir_contents`]): nur die eigenen Dateien des Ordners
//!   (Filter je Art), je Datei umbenennen oder kopieren + BLAKE3 vergleichen, erst dann das
//!   Original entfernen. Was sich nicht verschieben lässt, bleibt liegen und wird gemeldet.
//! * Datenbank ([`move_library`]): nur, wenn kein Programm sie offen hat. fotoLib merkt den
//!   Umzug in `paths.toml` vor, startet neu und führt ihn vor dem Öffnen der Datenbank aus
//!   ([`run_pending_library_move`]): WAL zurückschreiben, kopieren, Prüfsumme und
//!   `quick_check` der Kopie, Konfiguration umstellen, erst danach die alte Datei in den
//!   Papierkorb. fotoSync wird dafür über eine Anforderungsdatei beendet ([`request_fotosync_quit`])
//!   und danach wieder gestartet.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::paths::{self, Kind, LIBRARY_FILE, PathConfig};
use crate::tr;

/// Art des Laufwerks eines Ordners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Unknown,
}

/// Laufwerksart (Windows: Laufwerkstyp bzw. UNC = Netz; macOS/Linux: eingehängte externe Datenträger).
pub fn drive_kind(path: &Path) -> DriveKind {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(p)) = path.components().next() else { return DriveKind::Unknown };
        let letter = match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l as char,
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return DriveKind::Network,
            _ => return DriveKind::Unknown,
        };
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
        match unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) } {
            2 => DriveKind::Removable,
            3 => DriveKind::Fixed,
            4 => DriveKind::Network,
            _ => DriveKind::Unknown,
        }
    }
    #[cfg(not(windows))]
    {
        if crate::os::mounted_volumes().iter().any(|v| path.starts_with(v)) { DriveKind::Removable } else { DriveKind::Fixed }
    }
}

/// Freier Platz auf dem Laufwerk von `path` (der Ordner muss nicht existieren).
pub fn free_space(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|a| a.exists())?;
    #[cfg(windows)]
    {
        let w: Vec<u16> = existing.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
        let mut free = 0u64;
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(windows))]
    {
        crate::os::disk_space(existing).map(|(_, free)| free)
    }
}

/// Gehört die Datei (relativ zum Ordner) zu diesem Speicherort? Nur solche Dateien werden
/// verschoben oder gelöscht – falls jemand einen Ordner mit fremden Dateien gewählt hat.
pub fn belongs(kind: Kind, rel: &Path) -> bool {
    let name = rel.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = rel.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match kind {
        Kind::Library => name == LIBRARY_FILE || name == format!("{LIBRARY_FILE}-wal") || name == format!("{LIBRARY_FILE}-shm"),
        // `<2 Hex>\<Schlüssel>_t.jpg|_s.jpg` und `faces\<2 Hex>\<Hash>.jpg`
        Kind::Previews => {
            let parts: Vec<String> = rel.iter().map(|c| c.to_string_lossy().to_lowercase()).collect();
            let hex2 = |s: &str| s.len() == 2 && s.chars().all(|c| c.is_ascii_hexdigit());
            ext == "jpg"
                && match parts.as_slice() {
                    [d, _] => hex2(d),
                    [f, d, _] => f == "faces" && hex2(d),
                    _ => false,
                }
        }
        Kind::Models => rel.components().count() == 1 && ext == "onnx",
        Kind::Logs => rel.components().count() == 1 && matches!(ext.as_str(), "log" | "csv" | "txt"),
    }
}

/// Dateien des Speicherorts unter `dir`: (relativer Pfad, Größe).
pub fn own_files(kind: Kind, dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    walk_own(kind, dir, &|| false, &mut |rel, n| out.push((rel.to_path_buf(), n)));
    out.sort();
    out
}

/// Geht alle eigenen Dateien des Speicherorts durch (`f(relativer Pfad, Größe)`).
fn walk_own(kind: Kind, dir: &Path, cancel: &dyn Fn() -> bool, f: &mut dyn FnMut(&Path, u64)) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if cancel() {
            return;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                // Nur Cache-Unterordner durchsuchen; Modelle/Protokolle liegen flach
                if kind == Kind::Previews {
                    stack.push(p);
                }
            } else if ft.is_file()
                && let Ok(rel) = p.strip_prefix(dir)
                && belongs(kind, rel)
            {
                f(rel, e.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
}

/// Belegung eines Speicherorts (für die Anzeige in den Einstellungen).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Eigene Dateien des Speicherorts (siehe [`belongs`]); fremde Dateien im Ordner zählen nicht.
    pub files: u64,
    pub bytes: u64,
    /// Frei auf dem Laufwerk.
    pub free: Option<u64>,
}

impl Usage {
    /// „1,8 GB in 52.310 Dateien · 120,4 GB frei“ (Oberflächensprache).
    pub fn text(&self) -> String {
        let used = match self.files {
            0 => tr!("leer").to_string(),
            n => crate::trn!(n, "{size} in {n} Datei", "{size} in {n} Dateien", size = crate::size_text(self.bytes), n = crate::count_text(n)),
        };
        match self.free {
            Some(f) => tr!("{used} · {free} frei auf dem Laufwerk", used, free = crate::size_text(f)),
            None => used,
        }
    }
}

/// Zählt die eigenen Dateien eines Speicherorts (kann beim Vorschau-Cache dauern – im
/// Hintergrund aufrufen) und ermittelt den freien Platz. `cancel()` bricht ab (Teilergebnis).
pub fn usage(kind: Kind, dir: &Path, cancel: &dyn Fn() -> bool) -> Usage {
    let mut u = Usage::default();
    walk_own(kind, dir, cancel, &mut |_, n| {
        u.files += 1;
        u.bytes += n;
    });
    u.free = free_space(dir);
    u
}

/// Ergebnis der Zielprüfung.
#[derive(Debug, Default, Clone)]
pub struct TargetCheck {
    /// Gründe, warum der Ordner nicht geht (leer = geht).
    pub errors: Vec<String>,
    /// Hinweise (Netz-/Wechsellaufwerk, wenig Platz am Rand …).
    pub warnings: Vec<String>,
    /// Bytes, die umziehen würden.
    pub needed: u64,
    pub free: Option<u64>,
    /// Am Ziel liegt schon eine Datenbank.
    pub existing_library: bool,
}

impl TargetCheck {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Prüft `target` als neuen Ordner für `kind` (bisher `current`). Legt den Ordner an und
/// schreibt eine Probedatei.
pub fn check_target(kind: Kind, current: &Path, target: &Path) -> TargetCheck {
    let mut c = TargetCheck::default();
    if !target.is_absolute() {
        c.errors.push(tr!("Bitte einen vollständigen Pfad mit Laufwerk angeben.").into());
        return c;
    }
    if paths::same_path(current, target) {
        c.errors.push(tr!("Das ist schon der aktuelle Ordner.").into());
        return c;
    }
    if crate::library::path_under(target, current) && kind != Kind::Library {
        c.errors.push(tr!("Der neue Ordner liegt im bisherigen Ordner.").into());
    }
    if crate::library::path_under(current, target) && kind != Kind::Library {
        c.errors.push(tr!("Der bisherige Ordner liegt im neuen Ordner.").into());
    }
    if kind != Kind::Library && paths::same_path(target, &paths::app_dir()) {
        c.errors.push(tr!("Bitte einen eigenen Unterordner wählen, nicht den Konfigurationsordner.").into());
    }
    c.needed = own_files(kind, current).iter().map(|(_, n)| n).sum();
    if let Err(e) = probe_writable(target) {
        c.errors.push(tr!("Ordner nicht beschreibbar: {e}", e = format!("{e:#}")));
    }
    c.free = free_space(target);
    if let Some(free) = c.free {
        let need = c.needed + c.needed / 10 + (64 << 20);
        if kind != Kind::Previews && free < need {
            c.errors.push(tr!(
                "Zu wenig Platz: frei {free}, gebraucht etwa {need}.",
                free = crate::backup_state::format_bytes(free),
                need = crate::backup_state::format_bytes(need)
            ));
        } else if free < need {
            c.warnings.push(tr!("Wenig Platz ({free} frei): Der Cache wird dort nur teilweise Platz finden.", free = crate::backup_state::format_bytes(free)));
        }
    }
    match drive_kind(target) {
        DriveKind::Network => c.warnings.push(
            tr!("Netzlaufwerk: langsamer, und ist es nicht verbunden, fehlt der Ordner. Für die Datenbank nicht empfohlen (SQLite über das Netz kann Daten beschädigen).").into(),
        ),
        DriveKind::Removable => c.warnings.push(tr!("Wechseldatenträger: Ist er nicht eingesteckt, fehlt der Ordner und die Programme arbeiten nicht richtig.").into()),
        _ => {}
    }
    if kind == Kind::Library {
        c.existing_library = target.join(LIBRARY_FILE).is_file();
        if c.existing_library {
            c.warnings.push(tr!("Dort liegt schon eine library.sqlite. Sie kann übernommen werden; überschrieben wird sie nie.").into());
        }
    }
    c
}

/// Probedatei im Ordner bzw. – solange er noch nicht existiert – im nächsten vorhandenen
/// Elternordner (nichts anlegen, bevor der Nutzer zugestimmt hat).
fn probe_writable(dir: &Path) -> Result<()> {
    let dir = dir.ancestors().find(|a| a.is_dir()).with_context(|| format!("{}: Laufwerk nicht gefunden", dir.display()))?;
    let probe = dir.join(format!(".fotosync-schreibtest-{}", std::process::id()));
    std::fs::write(&probe, b"ok").with_context(|| format!("{} schreiben", probe.display()))?;
    std::fs::remove_file(&probe).ok();
    Ok(())
}

fn hash_file(p: &Path) -> Result<blake3::Hash> {
    let mut f = std::fs::File::open(p).with_context(|| format!("{} lesen", p.display()))?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).with_context(|| format!("{} lesen", p.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize())
}

/// Kopiert über `<ziel>.part`, prüft Länge und BLAKE3, benennt dann um.
fn copy_verified(src: &Path, dst: &Path) -> Result<()> {
    let part = PathBuf::from(format!("{}.part", dst.display()));
    let res = (|| -> Result<()> {
        std::fs::copy(src, &part).with_context(|| format!("{} → {}", src.display(), part.display()))?;
        std::fs::File::open(&part).and_then(|f| f.sync_all()).ok();
        let (a, b) = (std::fs::metadata(src)?.len(), std::fs::metadata(&part)?.len());
        ensure!(a == b, "Kopie von {} unvollständig ({b} von {a} Bytes)", src.display());
        ensure!(hash_file(src)? == hash_file(&part)?, "Kopie von {} weicht vom Original ab", src.display());
        std::fs::rename(&part, dst).with_context(|| format!("{} umbenennen", part.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

/// Ergebnis eines Umzugs.
#[derive(Debug, Default, Clone)]
pub struct MoveReport {
    pub moved: usize,
    pub bytes: u64,
    /// Dateien, die liegen blieben (mit Grund) – nichts davon ist verloren.
    pub skipped: Vec<String>,
    pub cancelled: bool,
}

/// Verschiebt die Dateien von `kind` aus `from` nach `to` (gleiche Unterordner). Nie wird eine
/// Datei am Ziel überschrieben; das Original wird erst nach geprüfter Kopie entfernt.
/// `progress(erledigte Bytes, gesamt)`.
pub fn move_dir_contents(kind: Kind, from: &Path, to: &Path, cancel: &dyn Fn() -> bool, progress: &mut dyn FnMut(u64, u64)) -> Result<MoveReport> {
    ensure!(kind != Kind::Library, "Die Datenbank zieht über move_library um");
    ensure!(!paths::same_path(from, to), "Quelle und Ziel sind gleich");
    std::fs::create_dir_all(to).with_context(|| format!("{} anlegen", to.display()))?;
    let files = own_files(kind, from);
    let total: u64 = files.iter().map(|(_, n)| n).sum();
    let mut rep = MoveReport::default();
    let mut done = 0u64;
    for (rel, len) in files {
        if cancel() {
            rep.cancelled = true;
            break;
        }
        let src = from.join(&rel);
        let dst = to.join(&rel);
        let r = (|| -> Result<()> {
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d)?;
            }
            if dst.exists() {
                // gleiche Datei schon da → nur das Original entfernen
                ensure!(
                    std::fs::metadata(&dst)?.len() == len && hash_file(&dst)? == hash_file(&src)?,
                    "am Ziel liegt schon eine andere Datei gleichen Namens"
                );
            } else if std::fs::rename(&src, &dst).is_ok() {
                return Ok(());
            } else {
                copy_verified(&src, &dst)?;
            }
            std::fs::remove_file(&src).context("kopiert, aber das Original ist in Benutzung und bleibt liegen")?;
            Ok(())
        })();
        match r {
            Ok(()) => {
                rep.moved += 1;
                rep.bytes += len;
            }
            Err(e) => rep.skipped.push(format!("{}: {e:#}", rel.display())),
        }
        done += len;
        progress(done, total);
    }
    remove_empty_dirs(from);
    Ok(rep)
}

/// Löscht die Cache-Dateien in `dir` endgültig (nur der Vorschau-Cache, jederzeit neu erzeugbar;
/// fremde Dateien bleiben).
pub fn delete_cache(dir: &Path) -> usize {
    let mut n = 0;
    for (rel, _) in own_files(Kind::Previews, dir) {
        if std::fs::remove_file(dir.join(rel)).is_ok() {
            n += 1;
        }
    }
    remove_empty_dirs(dir);
    n
}

/// Leere Unterordner (und den Ordner selbst, wenn leer) entfernen.
fn remove_empty_dirs(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                remove_empty_dirs(&e.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir); // scheitert, wenn nicht leer – gewollt
}

/// Die Datenbank-Dateien in `dir` (`library.sqlite`, `-wal`, `-shm`).
pub fn library_files(dir: &Path) -> [PathBuf; 3] {
    [dir.join(LIBRARY_FILE), dir.join(format!("{LIBRARY_FILE}-wal")), dir.join(format!("{LIBRARY_FILE}-shm"))]
}

/// Hat ein Prozess die Datenbank in `dir` offen? Windows: exklusives Öffnen scheitert.
/// macOS/Linux lässt sich das so nicht feststellen (`false`) – dort gilt [`running_programs`].
pub fn library_in_use(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        library_files(dir).iter().filter(|p| p.exists()).any(|p| std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(p).is_err())
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        false
    }
}

/// Programme der Familie, die außer diesem Prozess laufen (Anzeigenamen).
pub fn running_programs() -> Vec<&'static str> {
    const PROGRAMS: [(&str, &str); 4] = [("fotosync", "fotoSync"), ("fotolib", "fotoLib"), ("fotoviewer", "fotoViewer"), ("fujisims", "fujiSims")];
    let me = std::process::id();
    let names = process_names_except(me);
    PROGRAMS.iter().filter(|(exe, _)| names.iter().any(|n| n == exe)).map(|(_, label)| *label).collect()
}

/// Kleingeschriebene Programmnamen (ohne `.exe`) aller Prozesse außer `me`.
fn process_names_except(me: u32) -> Vec<String> {
    let mut out = Vec::new();
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            if e.th32ProcessID != me {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
                out.push(name.strip_suffix(".exe").unwrap_or(&name).to_string());
            }
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    #[cfg(not(windows))]
    {
        // `ps` gibt es auf macOS und Linux; Programme in App-Bündeln heißen wie die EXE
        if let Ok(o) = std::process::Command::new("ps").args(["-A", "-o", "pid=,comm="]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let mut it = line.split_whitespace();
                let (Some(pid), Some(cmd)) = (it.next(), it.next()) else { continue };
                if pid.parse::<u32>().ok() == Some(me) {
                    continue;
                }
                let name = Path::new(cmd).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                out.push(name);
            }
        }
    }
    out
}

fn quit_request_path() -> PathBuf {
    paths::app_dir().join("fotosync-quit.request")
}

/// Bittet fotoSync, sich zu beenden, sobald kein Sync und kein Backup läuft (für den Datenbank-Umzug).
pub fn request_fotosync_quit() -> std::io::Result<()> {
    std::fs::create_dir_all(paths::app_dir())?;
    std::fs::write(quit_request_path(), "quit")
}

/// Liegt eine Beenden-Anforderung vor (nur fotoSync)? Ältere als 10 Minuten verfallen.
pub fn fotosync_quit_requested() -> bool {
    let p = quit_request_path();
    match std::fs::metadata(&p).and_then(|m| m.modified()) {
        Ok(t) if t.elapsed().map(|d| d.as_secs() < 600).unwrap_or(true) => true,
        Ok(_) => {
            let _ = std::fs::remove_file(&p);
            false
        }
        Err(_) => false,
    }
}

pub fn clear_fotosync_quit_request() {
    let _ = std::fs::remove_file(quit_request_path());
}

/// Zieht die Datenbank von `from` nach `to` (Ordner). `use_existing`: die Datenbank am Ziel
/// übernehmen, nichts kopieren. Die alte Datei bleibt liegen – entfernt wird sie erst nach dem
/// Umstellen der Konfiguration ([`remove_old_library`]).
pub fn move_library(from: &Path, to: &Path, use_existing: bool) -> Result<String> {
    ensure!(!paths::same_path(from, to), "Quelle und Ziel sind gleich");
    let src = from.join(LIBRARY_FILE);
    let dst = to.join(LIBRARY_FILE);
    if use_existing {
        ensure!(dst.is_file(), "Am Ziel liegt keine library.sqlite");
        quick_check(&dst)?;
        return Ok(tr!("Vorhandene Datenbank in {to} übernommen. Die bisherige bleibt in {from}.", to = to.display(), from = from.display()));
    }
    if !src.is_file() {
        std::fs::create_dir_all(to).with_context(|| format!("{} anlegen", to.display()))?;
        return Ok(tr!("Noch keine Datenbank vorhanden – sie entsteht künftig in {to}.", to = to.display()));
    }
    ensure!(!dst.exists(), "In {} liegt schon eine library.sqlite – sie wird nicht überschrieben.", to.display());
    ensure!(!library_in_use(from), "Die Datenbank ist noch geöffnet. Bitte fotoSync, fotoViewer und weitere fotoLib-Fenster beenden.");
    // WAL in die Hauptdatei zurückschreiben, damit eine Datei genügt
    {
        let conn = rusqlite::Connection::open(&src).with_context(|| format!("{} öffnen", src.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).context("WAL zurückschreiben")?;
        ensure!(busy == 0, "Die Datenbank wird gerade benutzt (WAL nicht zurückgeschrieben)");
        conn.pragma_update(None, "journal_mode", "DELETE").context("Journal umstellen")?;
    }
    ensure!(!library_in_use(from), "Die Datenbank wurde inzwischen von einem anderen Programm geöffnet.");
    std::fs::create_dir_all(to).with_context(|| format!("{} anlegen", to.display()))?;
    copy_verified(&src, &dst)?;
    if let Err(e) = quick_check(&dst) {
        let _ = std::fs::remove_file(&dst);
        return Err(e);
    }
    let size = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
    Ok(tr!("Datenbank ({size}) nach {to} umgezogen und geprüft.", size = crate::backup_state::format_bytes(size), to = to.display()))
}

fn quick_check(db: &Path) -> Result<()> {
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).with_context(|| format!("{} öffnen", db.display()))?;
    let r: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0)).context("Datenbank prüfen")?;
    ensure!(r == "ok", "Prüfung der Datenbank {} fehlgeschlagen: {r}", db.display());
    Ok(())
}

/// Entfernt die alte Datenbank nach erfolgreichem Umzug (Papierkorb, wo es einen gibt).
pub fn remove_old_library(from: &Path) -> Result<()> {
    let files: Vec<PathBuf> = library_files(from).into_iter().filter(|p| p.exists()).collect();
    if files.is_empty() {
        return Ok(());
    }
    if crate::os::has_trash(from) {
        crate::os::trash(&files, false)
    } else {
        for f in &files {
            std::fs::remove_file(f).with_context(|| format!("{} entfernen", f.display()))?;
        }
        Ok(())
    }
}

/// Führt einen vorgemerkten Datenbank-Umzug aus (fotoLib beim Start, vor dem Öffnen der
/// Datenbank). `None` = nichts vorgemerkt. Der Vormerker wird in jedem Fall entfernt, damit
/// ein Fehler nicht bei jedem Start wiederkommt.
pub fn run_pending_library_move() -> Option<Result<String>> {
    let mut cfg = paths::config();
    let pending = cfg.pending_library_move.take()?;
    let from = paths::library_dir();
    // Das vorige fotoLib-Fenster schließt sich gerade – kurz warten, bis die Datei frei ist
    let t0 = std::time::Instant::now();
    while library_in_use(&from) && t0.elapsed() < std::time::Duration::from_secs(20) {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    let res = apply_library_move(&mut cfg, &from, &pending);
    match &res {
        Ok(m) => log::info!("Datenbank-Umzug: {m}"),
        Err(e) => log::error!("Datenbank-Umzug fehlgeschlagen: {e:#}"),
    }
    if res.is_err()
        && let Err(e) = paths::save_config(&cfg)
    {
        log::error!("paths.toml: {e:#}");
    }
    if pending.restart_fotosync {
        clear_fotosync_quit_request();
        start_fotosync();
    }
    Some(res)
}

/// Umzug ausführen und `cfg` (ohne Vormerker) mit neuem Ordner speichern.
fn apply_library_move(cfg: &mut PathConfig, from: &Path, pending: &paths::PendingMove) -> Result<String> {
    let mut msg = move_library(from, &pending.to, pending.use_existing)?;
    cfg.set(Kind::Library, Some(pending.to.clone()), &paths::default_dir(Kind::Library));
    paths::save_config(cfg).context("paths.toml speichern")?;
    if !pending.use_existing
        && let Err(e) = remove_old_library(from)
    {
        msg.push(' ');
        msg.push_str(&tr!("Die alte Datei in {from} ließ sich nicht entfernen ({e}) – sie kann gelöscht werden.", from = from.display(), e = format!("{e:#}")));
    }
    Ok(msg)
}

/// Startet fotoSync (neben der laufenden EXE), z. B. nach dem Umzug.
pub fn start_fotosync() {
    match crate::os::sibling_exe("fotosync") {
        Some(exe) => {
            if let Err(e) = std::process::Command::new(&exe).spawn() {
                log::warn!("fotoSync starten: {e}");
            }
        }
        None => log::warn!("fotoSync nicht gefunden"),
    }
}

/// Merkt den Datenbank-Umzug vor (ausgeführt beim nächsten Start von fotoLib).
pub fn schedule_library_move(to: PathBuf, use_existing: bool, restart_fotosync: bool) -> Result<()> {
    let mut cfg = paths::config();
    cfg.pending_library_move = Some(paths::PendingMove { to, use_existing, restart_fotosync });
    paths::save_config(&cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore_relocate_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn belongs_only_own_files() {
        assert!(belongs(Kind::Previews, Path::new("ab/abcdef_t.jpg")));
        assert!(belongs(Kind::Previews, Path::new("faces/0f/123.jpg")));
        assert!(!belongs(Kind::Previews, Path::new("Urlaub/IMG_1.jpg")));
        assert!(!belongs(Kind::Previews, Path::new("IMG_1.jpg")));
        assert!(belongs(Kind::Models, Path::new("siglip.onnx")));
        assert!(!belongs(Kind::Models, Path::new("x.onnx.part")));
        assert!(belongs(Kind::Logs, Path::new("fotosync.log")));
        assert!(!belongs(Kind::Logs, Path::new("sub/a.log")));
        assert!(belongs(Kind::Library, Path::new("library.sqlite-wal")));
    }

    #[test]
    fn move_cache_keeps_foreign_files_and_never_overwrites() {
        let base = tmp("cache");
        let (from, to) = (base.join("alt"), base.join("neu"));
        std::fs::create_dir_all(from.join("ab")).unwrap();
        std::fs::create_dir_all(from.join("faces").join("0f")).unwrap();
        std::fs::write(from.join("ab").join("k1_t.jpg"), b"thumb").unwrap();
        std::fs::write(from.join("ab").join("k2_s.jpg"), b"screen").unwrap();
        std::fs::write(from.join("faces").join("0f").join("f.jpg"), b"face").unwrap();
        std::fs::write(from.join("fremd.txt"), b"bleibt").unwrap();
        // am Ziel: gleiche Datei (wird übernommen) und andere Datei gleichen Namens (bleibt beides)
        std::fs::create_dir_all(to.join("ab")).unwrap();
        std::fs::write(to.join("ab").join("k1_t.jpg"), b"thumb").unwrap();
        std::fs::write(to.join("ab").join("k2_s.jpg"), b"anders").unwrap();
        let rep = move_dir_contents(Kind::Previews, &from, &to, &|| false, &mut |_, _| {}).unwrap();
        assert_eq!(rep.moved, 2);
        assert_eq!(rep.skipped.len(), 1);
        assert_eq!(std::fs::read(to.join("faces").join("0f").join("f.jpg")).unwrap(), b"face");
        assert!(!from.join("ab").join("k1_t.jpg").exists());
        assert_eq!(std::fs::read(from.join("ab").join("k2_s.jpg")).unwrap(), b"screen");
        assert_eq!(std::fs::read(to.join("ab").join("k2_s.jpg")).unwrap(), b"anders");
        assert!(from.join("fremd.txt").exists());
        assert!(!from.join("faces").exists(), "leere Ordner aufgeräumt");
        assert_eq!(delete_cache(&from), 1);
        assert!(from.join("fremd.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn usage_counts_only_own_files() {
        let base = tmp("usage");
        std::fs::create_dir_all(base.join("ab")).unwrap();
        std::fs::write(base.join("ab").join("k1_t.jpg"), vec![1u8; 1000]).unwrap();
        std::fs::write(base.join("ab").join("k2_s.jpg"), vec![1u8; 2000]).unwrap();
        std::fs::write(base.join("fremd.jpg"), vec![1u8; 5000]).unwrap();
        let u = usage(Kind::Previews, &base, &|| false);
        assert_eq!((u.files, u.bytes), (2, 3000));
        assert!(u.free.is_some_and(|f| f > 0));
        assert!(u.text().starts_with("3 KB in 2 Dateien · "), "{}", u.text());
        assert_eq!(usage(Kind::Models, &base.join("fehlt"), &|| false).files, 0);
        let leer = Usage { files: 0, bytes: 0, free: None };
        assert_eq!(leer.text(), "leer");
        let viel = Usage { files: 52_310, bytes: 1_932_735_284, free: None };
        assert_eq!(viel.text(), "1,8 GB in 52.310 Dateien");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copy_verified_detects_nothing_wrong_and_leaves_no_part() {
        let base = tmp("copy");
        std::fs::write(base.join("a.onnx"), vec![7u8; 300_000]).unwrap();
        copy_verified(&base.join("a.onnx"), &base.join("b.onnx")).unwrap();
        assert_eq!(std::fs::read(base.join("b.onnx")).unwrap().len(), 300_000);
        assert!(!base.join("b.onnx.part").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn library_move_copies_checks_and_keeps_original_until_removed() {
        let base = tmp("lib");
        let (from, to) = (base.join("alt"), base.join("neu"));
        std::fs::create_dir_all(&from).unwrap();
        {
            let lib = crate::library::Library::open(&from.join(LIBRARY_FILE)).unwrap();
            lib.conn.execute_batch("CREATE TABLE IF NOT EXISTS umzugtest (x); INSERT INTO umzugtest VALUES (42);").unwrap();
        }
        assert!(!library_in_use(&from));
        let msg = move_library(&from, &to, false).unwrap();
        assert!(msg.contains("umgezogen"), "{msg}");
        assert!(from.join(LIBRARY_FILE).exists(), "Original bleibt bis zum Umstellen");
        let conn = rusqlite::Connection::open(to.join(LIBRARY_FILE)).unwrap();
        let x: i64 = conn.query_row("SELECT x FROM umzugtest", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 42);
        drop(conn);
        // nie überschreiben
        assert!(move_library(&from, &to, false).is_err());
        // vorhandene übernehmen geht
        assert!(move_library(&from, &to, true).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn library_in_use_while_open() {
        let base = tmp("inuse");
        let lib = crate::library::Library::open(&base.join(LIBRARY_FILE)).unwrap();
        assert!(library_in_use(&base));
        assert!(move_library(&base, &base.join("neu"), false).is_err());
        drop(lib);
        assert!(!library_in_use(&base));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn check_target_rejects_nested_and_relative() {
        let base = tmp("check");
        let cur = base.join("cache");
        std::fs::create_dir_all(&cur).unwrap();
        assert!(!check_target(Kind::Previews, &cur, Path::new("relativ")).ok());
        assert!(!check_target(Kind::Previews, &cur, &cur.join("innen")).ok());
        assert!(!check_target(Kind::Previews, &cur, &cur).ok());
        let c = check_target(Kind::Previews, &cur, &base.join("neu"));
        assert!(c.ok(), "{:?}", c.errors);
        assert!(!base.join("neu").exists(), "Prüfen legt nichts an");
        let _ = std::fs::remove_dir_all(&base);
    }
}
