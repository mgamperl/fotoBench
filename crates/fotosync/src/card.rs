//! SD-Karten erkennen, identifizieren und Dateien auflisten.

use std::path::{Path, PathBuf};

use anyhow::Result;

use fotocore::tr;

use crate::config::{Config, FileKind};

pub const MARKER: &str = ".fotosync-id";

/// Alle Wechseldatenträger mit einem `DCIM`-Ordner, z. B. `["K:\\"]`.
#[cfg(windows)]
pub fn camera_drives() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_REMOVABLE: u32 = 2;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        let ty = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if ty == DRIVE_REMOVABLE && Path::new(&root).join("DCIM").is_dir() {
            out.push(root);
        }
    }
    out
}

/// macOS/Linux: eingehängte Datenträger unter `/Volumes`, `/media/<user>`
/// und `/run/media/<user>` mit einem `DCIM`-Ordner.
#[cfg(not(windows))]
pub fn camera_drives() -> Vec<String> {
    fotocore::os::mounted_volumes()
        .into_iter()
        .filter(|p| p.join("DCIM").is_dir())
        .map(|p| format!("{}/", p.display()))
        .collect()
}

pub fn read_marker(root: &str) -> Option<String> {
    let text = std::fs::read_to_string(Path::new(root).join(MARKER)).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("fotosync-card-id="))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn new_card_id(root: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let seed = format!("{nanos}-{}-{root}", std::process::id());
    blake3::hash(seed.as_bytes()).to_hex()[..16].to_string()
}

/// Schreibt die ID-Datei (versteckt) ins Hauptverzeichnis der Karte.
pub fn write_marker(root: &str, id: &str) -> Result<()> {
    let path = Path::new(root).join(MARKER);
    std::fs::write(&path, format!("fotosync-card-id={id}\n"))?;
    fotocore::os::set_hidden(&path);
    Ok(())
}

/// Seriennummer des Datenträgers (vom Formatieren). Erkennt, ob im Laufwerk noch dieselbe
/// Karte steckt. `None`, wenn keine Karte eingelegt ist oder das System sie nicht liefert.
#[cfg(windows)]
pub fn volume_serial(root: &str) -> Option<u32> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(wide.as_ptr(), std::ptr::null_mut(), 0, &mut serial, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0)
    };
    (ok != 0).then_some(serial)
}

#[cfg(not(windows))]
pub fn volume_serial(_root: &str) -> Option<u32> {
    None
}

/// Wirft die Karte aus. `serial` = [`volume_serial`] beim Sync: Steckt inzwischen eine andere
/// Karte im Laufwerk, passiert nichts. Kann einige Sekunden dauern (nicht im UI-Thread).
/// Fehler sind übersetzt und für die Anzeige gedacht.
pub fn eject(root: &str, serial: Option<u32>) -> std::result::Result<(), String> {
    if !Path::new(root).is_dir() || volume_serial(root) != serial {
        return Err(tr!("Die Karte steckt nicht mehr im Laufwerk.").to_string());
    }
    let r = eject_volume(root);
    match &r {
        Ok(()) => log::info!("Karte {root} ausgeworfen"),
        Err(e) => log::warn!("Karte {root} auswerfen: {e}"),
    }
    r
}

/// Wie „Auswerfen“ im Explorer: Datenträger sperren, aushängen, Medium auswerfen. Nur das
/// Medium, nicht das Gerät – sonst wäre der Kartenleser bis zum Neuanstecken weg. Lässt sich
/// der Datenträger nicht sperren (ein Programm hat noch Dateien offen), wird nichts erzwungen.
#[cfg(windows)]
fn eject_volume(root: &str) -> std::result::Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
    const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
    const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x002D_4804;
    const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;

    struct Volume(HANDLE);
    impl Drop for Volume {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    impl Volume {
        fn control(&self, code: u32, input: &[u8]) -> std::io::Result<()> {
            let mut n = 0u32;
            let inp = if input.is_empty() { std::ptr::null() } else { input.as_ptr().cast() };
            let ok = unsafe { DeviceIoControl(self.0, code, inp, input.len() as u32, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut()) };
            if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        }
    }

    let path: Vec<u16> = format!(r"\\.\{}", root.trim_end_matches('\\')).encode_utf16().chain(Some(0)).collect();
    let h = unsafe {
        CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(tr!("Kein Zugriff auf das Laufwerk: {e}", e = std::io::Error::last_os_error()));
    }
    let vol = Volume(h);
    // Virenscanner, Explorer und die eigene Kartenerkennung greifen kurz zu: bis zu 5 s versuchen
    let mut tries = 0;
    while let Err(e) = vol.control(FSCTL_LOCK_VOLUME, &[]) {
        tries += 1;
        if tries >= 20 {
            log::info!("Karte {root} sperren: {e}");
            return Err(tr!("Die Karte wird noch von einem anderen Programm benutzt.").to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    vol.control(FSCTL_DISMOUNT_VOLUME, &[]).map_err(|e| tr!("Auswerfen fehlgeschlagen: {e}", e))?;
    // eine mögliche Auswurfsperre aufheben; viele Kartenleser kennen das nicht
    let _ = vol.control(IOCTL_STORAGE_MEDIA_REMOVAL, &[0]);
    vol.control(IOCTL_STORAGE_EJECT_MEDIA, &[]).map_err(|e| tr!("Der Kartenleser hat das Auswerfen abgelehnt: {e}", e))
}

#[cfg(not(windows))]
fn eject_volume(root: &str) -> std::result::Result<(), String> {
    #[cfg(target_os = "macos")]
    let (cmd, args) = ("diskutil", ["eject", root]);
    #[cfg(not(target_os = "macos"))]
    let (cmd, args) = ("gio", ["mount", "--eject", root]);
    match std::process::Command::new(cmd).args(args).output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(tr!("Auswerfen fehlgeschlagen: {e}", e = String::from_utf8_lossy(&o.stderr).trim().to_string())),
        Err(e) => Err(tr!("Auswerfen fehlgeschlagen: {e}", e)),
    }
}

/// Zuletzt fertig synchronisierte Karte. Manche Kartenleser melden eine ausgeworfene Karte
/// sofort wieder als eingelegt; ohne diesen Merker begänne der Sync dann von vorne.
#[derive(Default)]
pub struct Reappeared {
    gone: std::collections::HashMap<String, std::time::Instant>,
}

impl Reappeared {
    const WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

    /// Laufwerk `root` hat keine Karte mehr.
    pub fn gone(&mut self, root: &str, now: std::time::Instant) {
        self.gone.insert(root.to_string(), now);
    }

    /// Ist die Karte in `root` dieselbe, die gerade fertig war (`synced`) und nur kurz fort?
    pub fn is_same(&mut self, root: &str, serial: Option<u32>, synced: Option<&(String, u32)>, now: std::time::Instant) -> bool {
        let Some(at) = self.gone.remove(root) else { return false };
        let same = synced.is_some_and(|(r, s)| r == root && Some(*s) == serial);
        same && now.duration_since(at) < Self::WINDOW
    }
}

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub size: u64,
    pub is_video: bool,
}

/// Listet alle Foto- und Videodateien unter `DCIM` rekursiv auf.
pub fn scan(root: &str, cfg: &Config) -> Vec<SourceFile> {
    let mut out = Vec::new();
    let mut stack = vec![Path::new(root).join("DCIM")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(md) = entry.metadata() else { continue };
            if md.is_dir() {
                stack.push(path);
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue; // z. B. macOS-Ressourcendateien
            }
            let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            if let Some(kind) = cfg.kind_of(&ext) {
                out.push(SourceFile { path, size: md.len(), is_video: matches!(kind, FileKind::Video) });
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn ejected_card_is_not_synced_again() {
        let t = Instant::now();
        let synced = ("K:\\".to_string(), 7);
        let s = |x: u64| t + Duration::from_secs(x);
        let mut r = Reappeared::default();
        // nie weg gewesen: neu eingesteckt
        assert!(!r.is_same("K:\\", Some(7), Some(&synced), t));
        // gleich wieder da: Leser meldet die ausgeworfene Karte
        r.gone("K:\\", t);
        assert!(r.is_same("K:\\", Some(7), Some(&synced), s(3)));
        // andere Karte, später wieder eingesteckt oder noch gar nicht synchronisiert
        r.gone("K:\\", t);
        assert!(!r.is_same("K:\\", Some(8), Some(&synced), s(3)));
        r.gone("K:\\", t);
        assert!(!r.is_same("K:\\", Some(7), Some(&synced), s(60)));
        r.gone("K:\\", t);
        assert!(!r.is_same("K:\\", Some(7), None, s(3)));
    }

    /// Fehlende oder gewechselte Karte: Fehler, ohne ein Laufwerk anzufassen.
    #[test]
    fn eject_refuses_other_card() {
        let dir = std::env::temp_dir().to_string_lossy().to_string();
        assert!(eject(&format!("{dir}\\gibt-es-nicht"), None).is_err());
        assert!(eject(&dir, Some(1)).is_err());
    }
}
