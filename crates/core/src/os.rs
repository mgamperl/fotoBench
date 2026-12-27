//! Betriebssystem-Anbindung ohne zusätzliche Abhängigkeiten: Dateien mit dem
//! Standardprogramm öffnen und im Dateimanager zeigen (Windows, macOS, Linux).

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

/// Öffnet Datei oder Ordner mit dem Standardprogramm (Browser für `.html`, Dateimanager
/// für Ordner).
pub fn open(path: &Path) -> Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        // explorer.exe öffnet Dateien mit dem verknüpften Programm, ohne Konsolenfenster
        let mut c = Command::new("explorer.exe");
        c.arg(path);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };
    cmd.spawn().with_context(|| format!("{} öffnen", path.display()))?;
    Ok(())
}

/// Zeigt eine Datei markiert im Dateimanager (Linux: öffnet den Ordner, der sie enthält).
/// Für Ordner öffnet sich der Ordner selbst.
pub fn reveal(path: &Path) -> Result<()> {
    if path.is_dir() {
        return open(path);
    }
    if !path.exists() {
        // z. B. Ordner inzwischen umbenannt: wenigstens den nächsten vorhandenen Ordner zeigen
        log::warn!("Im Dateimanager zeigen: {} gibt es nicht (mehr)", path.display());
        let dir = path.ancestors().skip(1).find(|p| p.is_dir()).context("kein vorhandener Ordner")?;
        return open(dir);
    }
    #[cfg(windows)]
    {
        // Shell-Funktion statt `explorer /select,…`: öffnet zuverlässig den richtigen Ordner
        // und markiert die Datei (auch bei Leerzeichen, Kommas und langen Pfaden). In einem
        // eigenen Thread, weil sie COM braucht und den Aufrufer nicht blockieren soll.
        let p = path.to_path_buf();
        std::thread::spawn(move || {
            if let Err(e) = select_in_explorer(&p) {
                log::warn!("{} im Explorer zeigen: {e:#}", p.display());
                // Notlösung: wenigstens den Ordner öffnen
                if let Some(d) = p.parent() {
                    let _ = open(d);
                }
            }
        });
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg("-R").arg(path).spawn().with_context(|| format!("{} im Finder zeigen", path.display()))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        open(path.parent().unwrap_or(path))
    }
}

/// Großes Fenstersymbol (Taskleiste, Alt+Tab) aller Fenster dieses Prozesses aus dem
/// Symbol der eigenen EXE setzen (Ressource 1), passend zur Bildschirmskalierung.
///
/// egui/winit setzt nur das kleine Symbol; für das große nimmt Windows sonst das EXE-Symbol
/// aus seinem Symbol-Cache – und der hält nach einem neuen Logo bei gleichem Pfad noch das
/// alte. Einmal je Prozess aufrufen, sobald das Fenster existiert (erster Frame).
pub fn set_taskbar_icon_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(windows)]
        set_taskbar_icon_win();
    });
}

/// Vor einem Datei-Dialog aufrufen und den Rückgabewert halten, bis er zu ist: Ist das eigene
/// Fenster „immer im Vordergrund“, läge der Dialog sonst unsichtbar dahinter und das Programm
/// schiene zu hängen. Andere Fenster bleiben unberührt.
#[must_use]
pub fn dialog_in_front() -> DialogInFront {
    DialogInFront {
        #[cfg(windows)]
        window: lower_topmost(),
    }
}

/// Stellt „immer im Vordergrund“ beim Verwerfen wieder her (siehe [`dialog_in_front`]).
pub struct DialogInFront {
    #[cfg(windows)]
    window: Option<windows::Win32::Foundation::HWND>,
}

impl Drop for DialogInFront {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(w) = self.window.take() {
            set_topmost(w, true);
        }
    }
}

/// Nimmt dem aktiven Fenster dieses Programms „immer im Vordergrund“, falls gesetzt.
#[cfg(windows)]
fn lower_topmost() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, GetWindowThreadProcessId, WS_EX_TOPMOST};
    let w = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
    if w.is_invalid() || pid != unsafe { GetCurrentProcessId() } || unsafe { GetWindowLongW(w, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 == 0 {
        return None;
    }
    set_topmost(w, false);
    Some(w)
}

#[cfg(windows)]
fn set_topmost(w: windows::Win32::Foundation::HWND, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    if let Err(e) = unsafe { SetWindowPos(w, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) } {
        log::warn!("Fenster im Vordergrund umschalten: {e}");
    }
}

#[cfg(windows)]
fn set_taskbar_icon_win() {
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, LoadImageW, SendMessageW, HICON, ICON_BIG, IMAGE_ICON, LR_DEFAULTCOLOR, WM_SETICON,
    };
    use windows::core::{BOOL, PCWSTR};

    unsafe extern "system" fn each(hwnd: HWND, _: LPARAM) -> BOOL {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != GetCurrentProcessId() {
                return BOOL(1);
            }
            let Ok(module) = GetModuleHandleW(PCWSTR::null()) else { return BOOL(0) };
            let dpi = GetDpiForWindow(hwnd).max(96);
            let size = (32 * dpi / 96) as i32;
            match LoadImageW(Some(HINSTANCE(module.0)), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                Ok(h) => {
                    SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(HICON(h.0).0 as isize)));
                }
                Err(e) => log::warn!("Taskleisten-Symbol: {e}"),
            }
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
}

#[cfg(windows)]
fn select_in_explorer(path: &Path) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    let wide = HSTRING::from(path.as_os_str());
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let pidl = ILCreateFromPathW(&wide);
        let res = if pidl.is_null() {
            Err(anyhow::anyhow!("Pfad unbekannt"))
        } else {
            let r = SHOpenFolderAndSelectItems(pidl, None, 0).map_err(anyhow::Error::from);
            ILFree(Some(pidl));
            r
        };
        if com {
            CoUninitialize();
        }
        res
    }
}

/// Hat das Laufwerk der Datei einen Papierkorb? Windows: nur lokale Festplatten (nicht
/// Netzlaufwerke, UNC-Pfade, Wechseldatenträger). macOS/Linux: absolute Pfade – gelingt das
/// Verschieben dort nicht (z. B. Netzfreigabe ohne Papierkorb), meldet [`trash`] einen Fehler
/// und die Datei bleibt erhalten.
pub fn has_trash(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(p)) = path.components().next() else { return false };
        let letter = match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l as char,
            _ => return false,
        };
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
        let t = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) };
        // DRIVE_FIXED = 3
        t == 3
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// Verschiebt Dateien in den Papierkorb (ohne Rückfrage, rückgängig machbar).
/// `warn_permanent`: Windows fragt nach, falls eine Datei doch nicht in den Papierkorb passt
/// (zu groß, Papierkorb abgeschaltet) und endgültig gelöscht würde.
pub fn trash<P: AsRef<Path>>(files: &[P], warn_permanent: bool) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::*;
        // doppelt nullterminierte Liste
        let mut from: Vec<u16> = Vec::new();
        for f in files {
            let f = f.as_ref();
            let abs = std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf());
            from.extend(abs.as_os_str().encode_wide());
            from.push(0);
        }
        from.push(0);
        let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI;
        if warn_permanent {
            flags |= FOF_WANTNUKEWARNING;
        }
        let mut op = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: windows::core::PCWSTR(from.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
        let rc = unsafe { SHFileOperationW(&mut op) };
        anyhow::ensure!(rc == 0, "Papierkorb: Fehler 0x{rc:X}");
        anyhow::ensure!(!op.fAnyOperationsAborted.as_bool(), "Löschen abgebrochen");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = warn_permanent;
        let abs: Vec<std::path::PathBuf> = files.iter().map(|f| std::path::absolute(f.as_ref()).unwrap_or_else(|_| f.as_ref().to_path_buf())).collect();
        trash::delete_all(&abs).map_err(|e| anyhow::anyhow!("Papierkorb: {e}"))
    }
}

/// Programm neben der laufenden EXE (z. B. `sibling_exe("fotolib")` → `<Ordner>/fotolib.exe`,
/// unter macOS/Linux ohne Endung).
pub fn sibling_exe(name: &str) -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let p = exe.parent()?.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    // macOS: Jedes Programm ist ein eigenes App-Bündel (fotoSync.app, fotoLib.app,
    // fotoViewer.app, fujiSims.app nebeneinander, siehe packaging/macos) – dann im Nachbar-Bündel suchen.
    #[cfg(target_os = "macos")]
    if !p.is_file()
        && let Some(apps) = exe.parent().and_then(|d| d.parent()).and_then(|d| d.parent()).and_then(|d| d.parent())
    {
        for bundle in ["fotoSync", "fotoLib", "fotoViewer", "fujiSims"] {
            let c = apps.join(format!("{bundle}.app/Contents/MacOS/{name}"));
            if c.is_file() {
                return Some(c);
            }
        }
    }
    Some(p)
}

/// Versteckt eine Datei (Windows: Attribut „versteckt“; macOS/Linux: Dateien mit
/// führendem Punkt sind ohnehin versteckt).
pub fn set_hidden(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let _ = unsafe { SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN) };
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// macOS/Linux: eingehängte externe Datenträger (`/Volumes/*` außer der Systemplatte,
/// `/media/*`, `/media/<user>/*`, `/run/media/<user>/*`). Unter Windows leer – dort
/// zählen Laufwerksbuchstaben.
pub fn mounted_volumes() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    #[cfg(not(windows))]
    {
        let dirs = |p: &Path| -> Vec<std::path::PathBuf> {
            std::fs::read_dir(p).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
        };
        #[cfg(target_os = "macos")]
        for v in dirs(Path::new("/Volumes")) {
            // die Systemplatte ist als Symlink auf `/` eingehängt
            if std::fs::canonicalize(&v).map(|c| c != Path::new("/")).unwrap_or(false) {
                out.push(v);
            }
        }
        #[cfg(not(target_os = "macos"))]
        for base in ["/media", "/run/media"] {
            for d in dirs(Path::new(base)) {
                // `/media/<user>/<label>` oder direkt `/media/<label>`
                if is_mount_point(&d) {
                    out.push(d);
                } else {
                    out.extend(dirs(&d).into_iter().filter(|x| is_mount_point(x)));
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_mount_point(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(p), p.parent().and_then(|q| std::fs::metadata(q).ok())) {
        (Ok(a), Some(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

/// (Gesamt, frei) in Bytes für das Dateisystem, auf dem `path` liegt (macOS/Linux).
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let f = s.f_frsize as u64;
    Some((s.f_blocks as u64 * f, s.f_bavail as u64 * f))
}

/// Bittet das System, eine Datei aus dem Lese-Cache zu werfen, damit das folgende Lesen
/// wirklich vom Datenträger kommt (Linux: `posix_fadvise`, sonst ohne Wirkung). Ersetzt
/// unter macOS/Linux das ungepufferte Lesen von Windows – schwächer, aber ohne
/// Ausrichtungsregeln.
pub fn drop_cache(path: &Path) {
    #[cfg(target_os = "linux")]
    if let Ok(f) = std::fs::File::open(path) {
        use std::os::fd::AsRawFd;
        let _ = f.sync_all();
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }
    #[cfg(target_os = "macos")]
    let _ = path;
    #[cfg(windows)]
    let _ = path;
}

/// Pfadtrenner, mit dem die Library Ordner speichert (`\` unter Windows, sonst `/`).
pub const SEP: char = std::path::MAIN_SEPARATOR;
pub const SEP_STR: &str = std::path::MAIN_SEPARATOR_STR;

/// Pfadtext mit einheitlichen Trennern: unter Windows `/` → `\`, sonst unverändert
/// (dort ist `\` ein gewöhnliches Zeichen in Dateinamen).
pub fn native_seps(s: &str) -> String {
    if cfg!(windows) { s.replace('/', "\\") } else { s.to_string() }
}

/// Name des Dateimanagers für Menütexte („Im Explorer zeigen“ usw.).
pub const FILE_MANAGER: &str = if cfg!(windows) {
    "Explorer"
} else if cfg!(target_os = "macos") {
    "Finder"
} else {
    "Dateimanager"
};

/// Prozessübergreifende Sperre über eine Datei im Programmordner (`paths::app_dir`, z. B. damit fotoSync und
/// fotoLib Hintergrundarbeit nicht doppelt machen). Solange der Rückgabewert lebt, gehört die
/// Sperre diesem Prozess; `None` = ein anderer hält sie.
pub fn try_lock_file(name: &str) -> Option<std::fs::File> {
    let p = crate::paths::app_dir().join(name);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    let f = o.open(p).ok()?;
    #[cfg(not(windows))]
    {
        use std::os::unix::io::AsRawFd;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return None;
        }
    }
    Some(f)
}

/// Wie lange sich Hintergrundarbeit nicht lesbare Dateien merkt, bevor sie es erneut versucht
/// (z. B. ein wieder angeschlossenes Laufwerk – ohne dass ein Programmneustart nötig ist).
pub const FAILED_RETRY: std::time::Duration = std::time::Duration::from_secs(3600);

/// Holt bis zu `limit` Arbeitsaufträge für Hintergrundarbeit. `fetch(n)` liefert die ersten `n`
/// Kandidaten in fester Reihenfolge (weniger als `n` = keine weiteren), `skip` sortiert bekannte
/// Fehlschläge aus. Reicht der Ausschnitt nicht, wird er vergrößert – sonst könnten viele nicht
/// erreichbare Dateien (getrenntes Laufwerk) den Ausschnitt füllen und die Arbeit fälschlich als
/// erledigt gelten lassen.
pub fn fetch_skipping<T>(limit: usize, mut fetch: impl FnMut(usize) -> Result<Vec<T>>, skip: impl Fn(&T) -> bool) -> Result<Vec<T>> {
    let mut n = limit.max(1) * 2;
    loop {
        let rows = fetch(n)?;
        let complete = rows.len() < n;
        let out: Vec<T> = rows.into_iter().filter(|t| !skip(t)).take(limit).collect();
        if out.len() >= limit || complete {
            return Ok(out);
        }
        n = n.saturating_mul(4);
    }
}

/// Senkt CPU-, E/A- und Speicher-Priorität des aktuellen Threads (für reine Hintergrundarbeit
/// auf einem eigenen Thread – gilt bis zu dessen Ende).
pub fn background_thread() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Startet die Vorberechnung der Duplikat-Prüfsummen auf einem eigenen Hintergrund-Thread.
/// `pause`: solange `true`, wird nicht gerechnet.
pub fn spawn_dup_hashing(pause: impl Fn() -> bool + Send + 'static) {
    let _ = std::thread::Builder::new().name("dup-hashes".into()).spawn(move || {
        background_thread();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        crate::dups::background_loop(&cancel, pause, |lib, failed| crate::dups::hash_step(lib, 40, failed, &cancel));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kandidaten 0..total in fester Reihenfolge, die ersten `bad` sind nicht lesbar.
    fn run(total: usize, bad: usize, limit: usize) -> Vec<usize> {
        fetch_skipping(limit, |n| Ok((0..total).take(n).collect()), |&i| i < bad).unwrap()
    }

    #[test]
    fn fetch_skipping_reaches_past_many_failures() {
        // mehr Fehlschläge als jede feste Grenze (früher 500) – der Rest muss trotzdem drankommen
        assert_eq!(run(3000, 2000, 16), (2000..2016).collect::<Vec<_>>());
        // nur noch Fehlschläge übrig: leer, ohne Endlosschleife
        assert!(run(700, 700, 16).is_empty());
        // weniger Arbeit als `limit`
        assert_eq!(run(10, 5, 16), vec![5, 6, 7, 8, 9]);
        assert!(run(0, 0, 16).is_empty());
    }
}
