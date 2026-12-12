//! Fotos in anderen Programmen öffnen („Öffnen in …“): bekannte Bildbearbeiter
//! (DxO PhotoLab, greycard, LightCraft, Lightroom Classic …) samt Aufrufparametern, die
//! Suche nach ihrem Installationsort und der Aufruf selbst.
//!
//! Ablauf: Der Nutzer wählt in den Einstellungen ein bekanntes Programm oder ein eigenes.
//! [`detect`] schlägt den Pfad vor – unter Windows aus der Registry (Herstellerschlüssel,
//! „Öffnen mit“-Einträge unter `HKCR\Applications`, `App Paths`, Deinstallations-Einträge)
//! und aus den üblichen Programmordnern. Findet sich nichts, gibt der Nutzer den Pfad selbst
//! an. [`launch`] startet das Programm mit den Dateien nach der Vorlage [`Tool::args`]:
//! `{file}` als eigenes Argument wird zu allen Dateien (je ein Argument), `{folder}` zum
//! Ordner der ersten Datei; in längerem Text stehen beide für die erste Datei bzw. ihren Ordner.
//!
//! Die Programme lesen und schreiben ihre eigenen Sidecars; fotoLib übergibt nur Pfade.
//!
//! **Regelmäßig prüfen** (siehe CLAUDE.md, Abschnitt „Externe Programme“): gibt es neue
//! verbreitete Bildprogramme oder neue Aufrufmöglichkeiten der bekannten (Befehlszeile,
//! Fundorte, Dateityp-Einträge)? Danach [`LAST_REVIEW`] auf das Prüfdatum setzen.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Datum der letzten Prüfung von [`KNOWN`] (neue Programme, geänderte Aufrufe, Fundorte).
pub const LAST_REVIEW: &str = "2026-12-12";

/// Ein eingerichtetes Programm (gespeichert in den Einstellungen des Programms).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tool {
    /// Kennung eines bekannten Programms ([`KNOWN`]) oder [`CUSTOM`].
    pub id: String,
    /// Name im Menü „Öffnen in“.
    pub name: String,
    /// Programmdatei (.exe); leer = noch nicht angegeben.
    pub exe: PathBuf,
    /// Aufrufvorlage mit `{file}` / `{folder}`.
    pub args: String,
    /// RAW-Datei der Aufnahme übergeben, wenn es eine gibt (sonst die angezeigte Datei).
    pub raw: bool,
}

impl Default for Tool {
    fn default() -> Self {
        Tool { id: CUSTOM.into(), name: String::new(), exe: PathBuf::new(), args: "{file}".into(), raw: false }
    }
}

impl Tool {
    /// Neues Programm nach der Vorlage eines bekannten (ohne Pfad).
    pub fn from_known(k: &Known) -> Tool {
        Tool { id: k.id.into(), name: k.name.into(), exe: PathBuf::new(), args: k.args.into(), raw: k.raw }
    }

    /// Eintrag eines bekannten Programms, falls es eines ist.
    pub fn known(&self) -> Option<&'static Known> {
        KNOWN.iter().find(|k| k.id == self.id)
    }

    /// Programm ist startbereit (Datei vorhanden).
    pub fn ready(&self) -> bool {
        !self.exe.as_os_str().is_empty() && self.exe.is_file()
    }

    /// Übergibt das Programm einen Ordner statt einzelner Dateien?
    pub fn wants_folder(&self) -> bool {
        self.args.contains("{folder}") && !self.args.contains("{file}")
    }
}

/// Kennung eines eigenen Programms.
pub const CUSTOM: &str = "custom";

/// Bekanntes Programm: wie es heißt, wie es aufgerufen wird und wo es zu suchen ist.
#[derive(Debug)]
pub struct Known {
    pub id: &'static str,
    pub name: &'static str,
    /// Dateiname der Programmdatei; `*` steht für beliebigen Text (z. B. Jahreszahl).
    pub exe: &'static str,
    /// Aufrufvorlage (siehe Modul-Doku).
    pub args: &'static str,
    /// RAW-Datei bevorzugen (RAW-Entwickler) statt der angezeigten Datei.
    pub raw: bool,
    /// Anfang des Namens im Deinstallations-Eintrag der Registry (Groß-/Kleinschreibung egal).
    pub uninstall: &'static str,
    /// Herstellerschlüssel in der Registry (unter HKLM und HKCU): Pfad mit `*` für die Version
    /// (höchste zuerst) und Name des Werts mit dem Installationsordner.
    pub reg: &'static [(&'static str, &'static str)],
    /// Ordner relativ zu den Programmordnern (`Program Files`, `Program Files (x86)`,
    /// `%LOCALAPPDATA%\Programs`); `*` im Namen erlaubt Versionsnummern.
    pub dirs: &'static [&'static str],
    /// Kurzer Hinweis zur Übergabe (Tooltip in den Einstellungen).
    pub note: &'static str,
}

/// Bekannte Programme. Aufrufe geprüft an den Dateityp-Einträgen, die die Programme selbst
/// in der Registry anlegen (`shell\open\command`), bzw. an ihrer Dokumentation.
pub const KNOWN: &[Known] = &[
    Known {
        id: "dxo-photolab",
        name: "DxO PhotoLab",
        exe: "DxO.PhotoLab.exe",
        // so ruft Windows PhotoLab für RAW/JPG auf („Öffnen mit“)
        args: "--mode=openwith {file}",
        raw: true,
        uninstall: "DxO PhotoLab",
        reg: &[(r"SOFTWARE\DxO\DxO PhotoLab *", "InstallPath")],
        dirs: &[r"DxO\DxO PhotoLab *"],
        note: crate::tk!("Öffnet die Dateien im Bearbeiten-Modus von PhotoLab."),
    },
    Known {
        id: "greycard",
        name: "greycard",
        exe: "greycard-ui.exe",
        args: "{file}",
        raw: true,
        uninstall: "greycard",
        reg: &[],
        dirs: &["greycard", r"greycard\bin"],
        note: crate::tk!("Öffnet die Datei im Editor von greycard."),
    },
    Known {
        id: "lightcraft",
        name: "LightCraft",
        exe: "lightcraft.exe",
        // LightCraft nimmt nur Ordner an (Import; schon bekannte Fotos werden übersprungen)
        args: "{folder}",
        raw: true,
        uninstall: "LightCraft",
        reg: &[],
        dirs: &["LightCraft", r"ArtCraft\LightCraft"],
        note: crate::tk!("LightCraft nimmt nur Ordner an: übergeben wird der Ordner des Fotos, LightCraft importiert ihn (schon bekannte Fotos überspringt es)."),
    },
    Known {
        id: "photocraft",
        name: "PhotoCraft",
        exe: "photocraft.exe",
        args: "{file}",
        raw: false,
        uninstall: "PhotoCraft",
        reg: &[],
        dirs: &["PhotoCraft", r"ArtCraft\PhotoCraft"],
        note: crate::tk!("Öffnet die Datei zum Bearbeiten."),
    },
    Known {
        id: "lightroom-classic",
        name: "Adobe Lightroom Classic",
        exe: "Lightroom.exe",
        args: "{file}",
        raw: true,
        uninstall: "Adobe Lightroom Classic",
        reg: &[],
        dirs: &[r"Adobe\Adobe Lightroom Classic"],
        note: crate::tk!("Lightroom Classic öffnet mit den Dateien den Import-Dialog."),
    },
    Known {
        id: "photoshop",
        name: "Adobe Photoshop",
        exe: "Photoshop.exe",
        args: "{file}",
        raw: false,
        uninstall: "Adobe Photoshop",
        reg: &[],
        dirs: &[r"Adobe\Adobe Photoshop *"],
        note: crate::tk!("RAW-Dateien öffnet Photoshop über Camera Raw."),
    },
    Known {
        id: "affinity-photo",
        name: "Affinity Photo",
        exe: "Photo.exe",
        args: "{file}",
        raw: false,
        uninstall: "Affinity Photo",
        reg: &[(r"SOFTWARE\Serif\Affinity\Photo\*", "Photo Install Path")],
        dirs: &[r"Affinity\Photo 2", r"Affinity\Photo"],
        note: crate::tk!("Öffnet die Datei; RAW-Dateien in der Entwicklungs-Persona."),
    },
    Known {
        id: "capture-one",
        name: "Capture One",
        exe: "CaptureOne.exe",
        args: "{file}",
        raw: true,
        uninstall: "Capture One",
        reg: &[],
        dirs: &[r"Capture One\Capture One*", "Capture One"],
        note: crate::tk!("Öffnet die Dateien in Capture One."),
    },
    Known {
        id: "on1-photo-raw",
        name: "ON1 Photo RAW",
        exe: "ON1 Photo RAW*.exe",
        args: "{file}",
        raw: true,
        uninstall: "ON1 Photo RAW",
        reg: &[],
        dirs: &[r"ON1\ON1 Photo RAW *"],
        note: crate::tk!("Öffnet die Dateien in ON1 Photo RAW."),
    },
    Known {
        id: "darktable",
        name: "darktable",
        exe: "darktable.exe",
        args: "{file}",
        raw: true,
        uninstall: "darktable",
        reg: &[],
        dirs: &[r"darktable\bin"],
        note: crate::tk!("Öffnet die Datei in der Dunkelkammer von darktable."),
    },
    Known {
        id: "rawtherapee",
        name: "RawTherapee",
        exe: "rawtherapee.exe",
        args: "{file}",
        raw: true,
        uninstall: "RawTherapee",
        reg: &[],
        dirs: &[r"RawTherapee\*", "RawTherapee"],
        note: crate::tk!("Öffnet die Datei im Editor von RawTherapee."),
    },
    Known {
        id: "gimp",
        name: "GIMP",
        exe: "gimp-*.exe",
        args: "{file}",
        raw: false,
        uninstall: "GIMP",
        reg: &[],
        dirs: &[r"GIMP 3\bin", r"GIMP 2\bin"],
        note: crate::tk!("Öffnet die Datei in GIMP."),
    },
];

/// Bekanntes Programm nach Kennung.
pub fn known(id: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.id == id)
}

/// Passt ein Dateiname auf ein Muster mit `*`? (Groß-/Kleinschreibung egal)
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.to_lowercase(), name.to_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == n;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !n.starts_with(first) || n.len() < first.len() + last.len() || !n.ends_with(last) {
        return false;
    }
    let mut rest = &n[first.len()..n.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// Zerlegt eine Aufrufvorlage in Argumente (Leerzeichen trennen, `"…"` hält zusammen).
pub fn split_args(template: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in template.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Argumente für den Aufruf: `{file}` allein wird zu allen Dateien, `{folder}` zu den Ordnern
/// (ohne doppelte), sonst ersetzt der Platzhalter im Text die erste Datei bzw. ihren Ordner.
/// Kommt keiner der Platzhalter vor, hängen die Dateien hinten an.
pub fn build_args(template: &str, files: &[PathBuf]) -> Vec<OsString> {
    let mut folders: Vec<PathBuf> = Vec::new();
    for f in files {
        if let Some(d) = f.parent().map(Path::to_path_buf)
            && !folders.iter().any(|x| x.as_os_str().eq_ignore_ascii_case(d.as_os_str()))
        {
            folders.push(d);
        }
    }
    let first = files.first().map(|p| p.display().to_string()).unwrap_or_default();
    let first_dir = folders.first().map(|p| p.display().to_string()).unwrap_or_default();
    let mut out: Vec<OsString> = Vec::new();
    let mut used = false;
    for a in split_args(template) {
        if a == "{file}" {
            out.extend(files.iter().map(|f| f.as_os_str().to_owned()));
            used = true;
        } else if a == "{folder}" {
            out.extend(folders.iter().map(|f| f.as_os_str().to_owned()));
            used = true;
        } else {
            used |= a.contains("{file}") || a.contains("{folder}");
            out.push(a.replace("{file}", &first).replace("{folder}", &first_dir).into());
        }
    }
    if !used {
        out.extend(files.iter().map(|f| f.as_os_str().to_owned()));
    }
    out
}

/// Startet das Programm mit diesen Dateien (wartet nicht auf das Ende).
pub fn launch(tool: &Tool, files: &[PathBuf]) -> Result<()> {
    if files.is_empty() {
        bail!("keine Datei zum Öffnen");
    }
    if !tool.ready() {
        bail!("{}: Programmdatei {} nicht gefunden", tool.name, tool.exe.display());
    }
    let mut cmd = std::process::Command::new(&tool.exe);
    cmd.args(build_args(&tool.args, files));
    // manche Programme suchen ihre DLLs/Daten relativ zum Arbeitsordner
    if let Some(dir) = tool.exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().with_context(|| format!("{} starten", tool.exe.display()))?;
    log::info!("{} geöffnet mit {} Datei(en)", tool.name, files.len());
    Ok(())
}

/// Sucht die Programmdatei eines bekannten Programms. Kann einige hundert Millisekunden
/// dauern (Registry, Ordner) – nicht im UI-Thread aufrufen.
pub fn detect(k: &Known) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win::detect(k)
    }
    #[cfg(not(windows))]
    {
        let _ = k;
        None
    }
}

/// Programmdatei `pattern` in `dir` oder einem Unterordner davon (eine Ebene, z. B. `bin`).
fn find_in(dir: &Path, pattern: &str) -> Option<PathBuf> {
    let direct = |d: &Path| -> Option<PathBuf> {
        if !pattern.contains('*') {
            let p = d.join(pattern);
            return p.is_file().then_some(p);
        }
        let mut hits: Vec<PathBuf> = std::fs::read_dir(d)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.file_name().is_some_and(|n| name_matches(pattern, &n.to_string_lossy())))
            .collect();
        // neueste Version zuerst (z. B. „ON1 Photo RAW 2026.exe“ vor 2025)
        hits.sort();
        hits.pop()
    };
    if let Some(p) = direct(dir) {
        return Some(p);
    }
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subs.sort();
    subs.iter().rev().find_map(|s| direct(s))
}

/// Ordner nach einem relativen Muster unter `base` (`*` im Namen erlaubt; neueste zuerst).
fn expand_dirs(base: &Path, rel: &str) -> Vec<PathBuf> {
    let mut cur = vec![base.to_path_buf()];
    for part in rel.split('\\').filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for d in &cur {
            if part.contains('*') {
                let mut found: Vec<PathBuf> = std::fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| name_matches(part, &n.to_string_lossy())))
                    .collect();
                found.sort();
                found.reverse();
                next.extend(found);
            } else {
                let p = d.join(part);
                if p.is_dir() {
                    next.push(p);
                }
            }
        }
        cur = next;
    }
    cur
}

/// Programmdatei aus einer Befehlszeile wie `"C:\…\x.exe" --mode "%1"` (erstes Argument).
pub fn exe_from_command(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let exe = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => {
            // ohne Anführungszeichen: bis einschließlich „.exe“
            let end = cmd.to_ascii_lowercase().find(".exe")? + 4;
            &cmd[..end]
        }
    };
    let exe = exe.trim();
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

#[cfg(windows)]
mod win {
    use std::path::{Path, PathBuf};

    use winreg::RegKey;
    use winreg::enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};

    use super::{Known, exe_from_command, expand_dirs, find_in, name_matches};

    fn ok(p: PathBuf, k: &Known) -> Option<PathBuf> {
        (p.is_file() && p.file_name().is_some_and(|n| name_matches(k.exe, &n.to_string_lossy()))).then_some(p)
    }

    pub(super) fn detect(k: &Known) -> Option<PathBuf> {
        vendor(k)
            .or_else(|| open_with(k))
            .or_else(|| app_paths(k))
            .or_else(|| uninstall(k))
            .or_else(|| program_dirs(k))
    }

    /// Herstellerschlüssel ([`Known::reg`]), z. B. `HKLM\SOFTWARE\DxO\DxO PhotoLab 9\InstallPath`.
    fn vendor(k: &Known) -> Option<PathBuf> {
        for (path, value) in k.reg {
            for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
                for key in expand_keys(&RegKey::predef(root), path) {
                    let dir: String = key.get_value(value).unwrap_or_default();
                    if !dir.is_empty()
                        && let Some(p) = find_in(Path::new(dir.trim_matches('"')), k.exe)
                    {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    /// Schlüssel nach einem Pfad mit `*` je Teil (höchste Version zuerst, Zahlen nach Wert).
    fn expand_keys(root: &RegKey, path: &str) -> Vec<RegKey> {
        let Ok(top) = root.open_subkey_with_flags("", KEY_READ) else { return Vec::new() };
        let mut cur = vec![top];
        for part in path.split('\\').filter(|s| !s.is_empty()) {
            let mut next = Vec::new();
            for k in &cur {
                if part.contains('*') {
                    let mut names: Vec<String> = k.enum_keys().flatten().filter(|n| name_matches(part, n)).collect();
                    names.sort_by_key(|n| std::cmp::Reverse(version_of(n)));
                    next.extend(names.iter().filter_map(|n| k.open_subkey_with_flags(n, KEY_READ | KEY_WOW64_64KEY).ok()));
                } else if let Ok(c) = k.open_subkey_with_flags(part, KEY_READ | KEY_WOW64_64KEY) {
                    next.push(c);
                }
            }
            cur = next;
        }
        cur
    }

    /// Letzte Zahl im Namen („DxO PhotoLab 10“ → 10) zum Sortieren nach Version.
    fn version_of(name: &str) -> u32 {
        name.rsplit(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty()).and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    /// „Öffnen mit“-Eintrag `HKCR\Applications\<exe>\shell\open\command`.
    fn open_with(k: &Known) -> Option<PathBuf> {
        if k.exe.contains('*') {
            return None;
        }
        let key = RegKey::predef(HKEY_CLASSES_ROOT).open_subkey(format!(r"Applications\{}\shell\open\command", k.exe)).ok()?;
        let cmd: String = key.get_value("").ok()?;
        ok(exe_from_command(&cmd)?, k)
    }

    /// `App Paths` (wie `Win+R` Programme findet).
    fn app_paths(k: &Known) -> Option<PathBuf> {
        if k.exe.contains('*') {
            return None;
        }
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let path = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{}", k.exe);
            if let Ok(key) = RegKey::predef(root).open_subkey_with_flags(&path, KEY_READ | KEY_WOW64_64KEY) {
                let v: String = key.get_value("").unwrap_or_default();
                if let Some(p) = ok(PathBuf::from(v.trim_matches('"')), k) {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Deinstallations-Einträge (Name passt): Installationsordner bzw. Symbol-Datei.
    fn uninstall(k: &Known) -> Option<PathBuf> {
        let want = k.uninstall.to_lowercase();
        let sources = [
            (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
            (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
            (HKEY_CURRENT_USER, KEY_WOW64_64KEY),
        ];
        let mut found: Vec<(String, PathBuf)> = Vec::new();
        for (root, view) in sources {
            let Ok(list) = RegKey::predef(root).open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", KEY_READ | view) else { continue };
            for name in list.enum_keys().flatten() {
                let Ok(e) = list.open_subkey(&name) else { continue };
                let display: String = e.get_value("DisplayName").unwrap_or_default();
                if !display.to_lowercase().starts_with(&want) {
                    continue;
                }
                let loc: String = e.get_value("InstallLocation").unwrap_or_default();
                let icon: String = e.get_value("DisplayIcon").unwrap_or_default();
                let icon = PathBuf::from(icon.split(',').next().unwrap_or("").trim_matches('"'));
                let hit = (!loc.is_empty())
                    .then(|| find_in(Path::new(loc.trim_matches('"')), k.exe))
                    .flatten()
                    .or_else(|| ok(icon.clone(), k))
                    .or_else(|| icon.parent().filter(|d| !d.as_os_str().is_empty()).and_then(|d| find_in(d, k.exe)));
                if let Some(p) = hit {
                    found.push((display, p));
                }
            }
        }
        // mehrere Versionen: die mit dem „größten“ Namen (z. B. 2026 vor 2025)
        found.sort();
        found.pop().map(|(_, p)| p)
    }

    /// Übliche Programmordner.
    fn program_dirs(k: &Known) -> Option<PathBuf> {
        let mut bases: Vec<PathBuf> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            bases.push(PathBuf::from(l).join("Programs"));
        }
        bases.dedup();
        for base in &bases {
            for rel in k.dirs {
                for d in expand_dirs(base, rel) {
                    if let Some(p) = find_in(&d, k.exe) {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern() {
        assert!(name_matches("ON1 Photo RAW*.exe", "ON1 Photo RAW 2026.exe"));
        assert!(name_matches("gimp-*.exe", "GIMP-3.0.EXE"));
        assert!(!name_matches("gimp-*.exe", "gimp-console.dll"));
        assert!(name_matches("DxO.PhotoLab.exe", "dxo.photolab.exe"));
        assert!(!name_matches("Photo.exe", "Photos.exe"));
        assert!(name_matches("a*b*c", "a-x-b-y-c"));
    }

    #[test]
    fn args() {
        let files = vec![PathBuf::from(r"D:\F\a b.RAF"), PathBuf::from(r"D:\F\c.RAF"), PathBuf::from(r"D:\G\d.JPG")];
        let s = |v: Vec<OsString>| v.into_iter().map(|o| o.to_string_lossy().to_string()).collect::<Vec<_>>();
        assert_eq!(s(build_args("--mode=openwith {file}", &files)), vec!["--mode=openwith", r"D:\F\a b.RAF", r"D:\F\c.RAF", r"D:\G\d.JPG"]);
        assert_eq!(s(build_args("{folder}", &files)), vec![r"D:\F", r"D:\G"]);
        assert_eq!(s(build_args(r#"-open "{file}""#, &files[..1])), vec!["-open", r"D:\F\a b.RAF"]);
        assert_eq!(s(build_args("--input={file}", &files)), vec![r"--input=D:\F\a b.RAF"]);
        assert_eq!(s(build_args("", &files[..1])), vec![r"D:\F\a b.RAF"]);
        assert_eq!(split_args(r#"a "b c"  "" d"#), vec!["a", "b c", "", "d"]);
    }

    #[test]
    fn command_line() {
        assert_eq!(exe_from_command(r#""C:\Program Files\DxO\DxO PhotoLab 9\DxO.PhotoLab.exe" --mode=openwith "%1""#), Some(PathBuf::from(r"C:\Program Files\DxO\DxO PhotoLab 9\DxO.PhotoLab.exe")));
        assert_eq!(exe_from_command(r"C:\Tools\x.exe %1"), Some(PathBuf::from(r"C:\Tools\x.exe")));
    }

    #[test]
    fn find_with_pattern() {
        let dir = std::env::temp_dir().join(format!("fotocore-openwith-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(r"ON1\ON1 Photo RAW 2025")).unwrap();
        std::fs::create_dir_all(dir.join(r"ON1\ON1 Photo RAW 2026")).unwrap();
        std::fs::write(dir.join(r"ON1\ON1 Photo RAW 2025\ON1 Photo RAW 2025.exe"), b"").unwrap();
        std::fs::write(dir.join(r"ON1\ON1 Photo RAW 2026\ON1 Photo RAW 2026.exe"), b"").unwrap();
        let dirs = expand_dirs(&dir, r"ON1\ON1 Photo RAW *");
        assert_eq!(dirs.len(), 2);
        let p = find_in(&dirs[0], "ON1 Photo RAW*.exe").unwrap();
        assert!(p.ends_with("ON1 Photo RAW 2026.exe"));
        std::fs::create_dir_all(dir.join(r"darktable\bin")).unwrap();
        std::fs::write(dir.join(r"darktable\bin\darktable.exe"), b"").unwrap();
        assert!(find_in(&dir.join("darktable"), "darktable.exe").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Zeigt, was die Suche auf diesem Rechner findet (nur lesend):
/// `cargo test -p fotocore open_with::show_detected -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn show_detected() {
    for k in KNOWN {
        let t = std::time::Instant::now();
        let r = detect(k);
        println!("{:<26} {:>4} ms  {r:?}", k.name, t.elapsed().as_millis());
    }
}
