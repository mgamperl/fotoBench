//! SD-Karten erkennen, identifizieren und Dateien auflisten.

use std::path::{Path, PathBuf};

use anyhow::Result;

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
