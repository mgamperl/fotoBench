//! Bestehenden Ordner prüfen und nach dem aktuellen Namensschema umbenennen
//! bzw. verschieben.
//!
//! * Ereignisname: wird aus dem bisherigen Ordnernamen zurückgewonnen, falls
//!   die Ordnervorlage `{event}` enthält (z. B. `20261206_Weihnachtsmarkt`).
//! * Sidecars (`DSCF0001.xmp`, `DSCF0001.RAF.xmp`, `.dop`, `.pp3`) wandern mit.
//! * Nichts wird überschrieben. Liegt am Ziel bereits eine identische Datei,
//!   bleibt die Quelle unverändert (Duplikat).
//! * Auf demselben Laufwerk wird umbenannt; über Laufwerksgrenzen wird
//!   kopiert, verifiziert und erst dann die Quelle gelöscht.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{anyhow, bail, Context, Result};

use crate::config::{Config, FileKind};
use crate::sync;
use fotocore::meta;
use fotocore::naming::{self, Values};

const EVENT_MARK: &str = "FOTOSYNCEVENTMARK";
const FILE_SIDECARS: &[&str] = &["xmp", "dop", "pp3"];

#[derive(Debug, Clone)]
pub struct Move {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub event: String,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub root: PathBuf,
    pub total: usize,
    pub correct: usize,
    pub moves: Vec<Move>,
    /// (Quelle, identische Datei am Ziel)
    pub duplicates: Vec<(PathBuf, PathBuf)>,
    pub errors: Vec<String>,
}

fn list_files(root: &Path, cfg: &Config) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let ext = p.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                if let Some(k) = cfg.kind_of(&ext) {
                    out.push((p, matches!(k, FileKind::Video)));
                }
            }
        }
    }
    out.sort();
    out
}

/// Gewinnt den Ereignisnamen aus dem bisherigen Ordner zurück.
fn guess_event(folder_tpl: &str, v: &Values, current_dir: &Path) -> String {
    let marked = Values { event: EVENT_MARK, ..*v };
    let Ok(rendered) = naming::render(folder_tpl, &marked) else { return String::new() };
    let rendered = naming::tidy_path(&rendered);
    let tpl_parts: Vec<&str> = rendered.split('\\').collect();
    let Some(idx) = tpl_parts.iter().position(|p| p.contains(EVENT_MARK)) else { return String::new() };
    let from_end = tpl_parts.len() - 1 - idx;
    let cur_parts: Vec<String> = current_dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if from_end >= cur_parts.len() {
        return String::new();
    }
    let cur = &cur_parts[cur_parts.len() - 1 - from_end];
    let (prefix, suffix) = tpl_parts[idx].split_once(EVENT_MARK).unwrap();
    if cur.len() > prefix.len() + suffix.len()
        && cur.to_lowercase().starts_with(&prefix.to_lowercase())
        && cur.to_lowercase().ends_with(&suffix.to_lowercase())
    {
        cur[prefix.len()..cur.len() - suffix.len()].trim().to_string()
    } else {
        String::new()
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

pub fn analyze(root: &Path, cfg: &Config, keep_event: bool, mut progress: impl FnMut(usize, usize)) -> Result<Analysis> {
    if !root.is_dir() {
        bail!("Ordner {} existiert nicht", root.display());
    }
    let patterns = naming::compile_patterns(&cfg.remove_patterns).map_err(|e| anyhow!(e))?;
    let files = list_files(root, cfg);
    let mut a = Analysis { root: root.to_path_buf(), total: files.len(), ..Default::default() };
    let mut used: HashSet<String> = HashSet::new();
    for (i, (src, video)) in files.iter().enumerate() {
        progress(i, files.len());
        let m = meta::read(src, *video);
        let orig = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = src.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = naming::clean_name(&orig, &patterns);
        let folder_tpl = if *video { &cfg.video_folder } else { &cfg.photo_folder };
        let base = Values { taken: m.taken, name: &name, orig: &orig, ext: &ext, meta: &m, event: "", card: "" };
        let event = if keep_event { guess_event(folder_tpl, &base, src.parent().unwrap_or(root)) } else { String::new() };
        let v = Values { event: &event, ..base };
        let render = || -> Result<PathBuf, String> {
            let folder = naming::tidy_path(&naming::render(folder_tpl, &v)?);
            let mut stem = naming::render(&cfg.file_name, &v)?;
            if stem.trim().is_empty() {
                stem = orig.clone();
            }
            Ok(PathBuf::from(folder).join(format!("{stem}.{ext}")))
        };
        let target = match render() {
            Ok(t) => t,
            Err(e) => {
                a.errors.push(format!("{}: {e}", src.display()));
                continue;
            }
        };
        if same_path(&target, src) {
            a.correct += 1;
            used.insert(target.to_string_lossy().to_lowercase());
            continue;
        }
        // Freien Zielnamen suchen; identische vorhandene Datei = Duplikat
        let stem = target.file_stem().unwrap().to_string_lossy().to_string();
        let dir = target.parent().unwrap().to_path_buf();
        let mut dest = target.clone();
        let mut duplicate = None;
        for n in 1.. {
            let key = dest.to_string_lossy().to_lowercase();
            if same_path(&dest, src) {
                break; // eigener Name mit Suffix ist bereits korrekt
            }
            if !used.contains(&key) && !dest.exists() {
                break;
            }
            if dest.exists() && !used.contains(&key) && is_identical(src, &dest).unwrap_or(false) {
                duplicate = Some(dest.clone());
                break;
            }
            dest = dir.join(format!("{stem}_{n}.{ext}"));
        }
        if let Some(d) = duplicate {
            a.duplicates.push((src.clone(), d));
            continue;
        }
        if same_path(&dest, src) {
            a.correct += 1;
            used.insert(dest.to_string_lossy().to_lowercase());
            continue;
        }
        used.insert(dest.to_string_lossy().to_lowercase());
        a.moves.push(Move { src: src.clone(), dest, event });
    }
    progress(files.len(), files.len());
    Ok(a)
}

fn is_identical(a: &Path, b: &Path) -> Result<bool> {
    if std::fs::metadata(a)?.len() != std::fs::metadata(b)?.len() {
        return Ok(false);
    }
    Ok(sync::hash_file(a, false)? == sync::hash_file(b, false)?)
}

fn same_volume(a: &Path, b: &Path) -> bool {
    match (a.components().next(), b.components().next()) {
        (Some(Component::Prefix(x)), Some(Component::Prefix(y))) => {
            x.as_os_str().to_string_lossy().eq_ignore_ascii_case(&y.as_os_str().to_string_lossy())
        }
        _ => false,
    }
}

#[cfg(windows)]
fn move_file(from: &Path, to: &Path, allow_copy: bool) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH};
    let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = if allow_copy { MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH } else { 0 };
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), flags) } == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("{} → {}", from.display(), to.display()));
    }
    Ok(())
}

/// macOS/Linux: nur innerhalb eines Dateisystems (sonst kopiert `move_media`).
/// Ein vorhandenes Ziel wird nie ersetzt.
#[cfg(not(windows))]
fn move_file(from: &Path, to: &Path, _allow_copy: bool) -> Result<()> {
    if to.exists() {
        bail!("{} existiert bereits", to.display());
    }
    std::fs::rename(from, to).with_context(|| format!("{} → {}", from.display(), to.display()))
}

/// Verschiebt eine Bilddatei sicher. Gibt den tatsächlichen Zielpfad zurück.
fn move_media(src: &Path, dest: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dest.parent().unwrap())?;
    if same_volume(src, dest) {
        move_file(src, dest, false)?;
        return Ok(dest.to_path_buf());
    }
    // Über Laufwerksgrenzen: kopieren, verifizieren, dann Quelle löschen
    let size = std::fs::metadata(src)?.len();
    let item = sync::PlanItem { src: src.to_path_buf(), size, dest: dest.to_path_buf(), date_source: "" };
    let r = sync::execute(std::slice::from_ref(&item), &AtomicBool::new(false), |_| {}).remove(0);
    let final_dest = match &r.outcome {
        sync::Outcome::Copied { dest, .. } | sync::Outcome::AlreadyPresent { dest, .. } => dest.clone(),
        sync::Outcome::Failed(e) => bail!("{e}"),
    };
    sync::delete_verified(&r)?;
    Ok(final_dest)
}

pub struct ExecReport {
    pub moved: usize,
    pub sidecars: usize,
    pub removed_dirs: usize,
    pub errors: Vec<String>,
    pub log_file: PathBuf,
}

pub fn execute(a: &Analysis, remove_empty_dirs: bool, mut progress: impl FnMut(usize, usize, &Path)) -> ExecReport {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let log_file = crate::config::log_dir().join(format!("umbenennen-{stamp}.csv"));
    let _ = std::fs::create_dir_all(crate::config::log_dir());
    let mut log_lines = vec!["alt;neu".to_string()];
    let lib = fotocore::library::Library::open_default().ok();
    let mut rep = ExecReport { moved: 0, sidecars: 0, removed_dirs: 0, errors: Vec::new(), log_file: log_file.clone() };
    let mut shared_done: HashSet<String> = HashSet::new();
    let mut touched_dirs: HashSet<PathBuf> = HashSet::new();

    for (i, m) in a.moves.iter().enumerate() {
        progress(i, a.moves.len(), &m.dest);
        let dest = match move_media(&m.src, &m.dest) {
            Ok(d) => d,
            Err(e) => {
                rep.errors.push(format!("{}: {e:#}", m.src.display()));
                continue;
            }
        };
        rep.moved += 1;
        log_lines.push(format!("{};{}", m.src.display(), dest.display()));
        if let Some(dir) = m.src.parent() {
            touched_dirs.insert(dir.to_path_buf());
        }
        if let Some(lib) = &lib {
            if let Err(e) = lib.move_file(&m.src, &dest) {
                log::warn!("Library nachführen {}: {e:#}", dest.display());
            }
        }
        fotocore::preview::move_cached(&m.src, &dest);

        // Sidecars mitnehmen
        let src_dir = m.src.parent().unwrap();
        let dest_dir = dest.parent().unwrap();
        let src_name = m.src.file_name().unwrap().to_string_lossy().to_string();
        let dest_name = dest.file_name().unwrap().to_string_lossy().to_string();
        let src_stem = m.src.file_stem().unwrap().to_string_lossy().to_string();
        let dest_stem = dest.file_stem().unwrap().to_string_lossy().to_string();
        let mut pairs: Vec<(PathBuf, PathBuf)> = FILE_SIDECARS
            .iter()
            .map(|x| (src_dir.join(format!("{src_name}.{x}")), dest_dir.join(format!("{dest_name}.{x}"))))
            .collect();
        // Gemeinsames Sidecar der Gruppe (Lightroom-Stil: DSCF0001.xmp) – einmal pro Gruppe
        let shared = src_dir.join(format!("{src_stem}.xmp"));
        if shared_done.insert(shared.to_string_lossy().to_lowercase()) {
            pairs.push((shared, dest_dir.join(format!("{dest_stem}.xmp"))));
        }
        for (s, d) in pairs {
            if !s.exists() {
                continue;
            }
            if d.exists() {
                rep.errors.push(fotocore::tr!("Sidecar nicht verschoben, Ziel existiert: {path}", path = d.display()));
                continue;
            }
            match move_file(&s, &d, true) {
                Ok(()) => {
                    rep.sidecars += 1;
                    log_lines.push(format!("{};{}", s.display(), d.display()));
                }
                Err(e) => rep.errors.push(format!("{e:#}")),
            }
        }
    }
    progress(a.moves.len(), a.moves.len(), Path::new(""));

    if remove_empty_dirs {
        let mut dirs: Vec<PathBuf> = touched_dirs.into_iter().collect();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in dirs {
            let mut cur = d;
            while cur.starts_with(&a.root) && cur != a.root {
                let empty = std::fs::read_dir(&cur).map(|mut r| r.next().is_none()).unwrap_or(false);
                if !empty || std::fs::remove_dir(&cur).is_err() {
                    break;
                }
                rep.removed_dirs += 1;
                match cur.parent() {
                    Some(p) => cur = p.to_path_buf(),
                    None => break,
                }
            }
        }
    }

    if let Err(e) = std::fs::write(&log_file, log_lines.join("\r\n")) {
        log::warn!("Protokoll schreiben: {e}");
    }
    log::info!("Umbenennen in {}: {} Dateien, {} Sidecars, {} Fehler", a.root.display(), rep.moved, rep.sidecars, rep.errors.len());
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            photo_folder: r"{date:yyyy}\{date:yyyymmdd}[_{event}]".into(),
            ..Config::default()
        }
    }

    #[test]
    fn event_is_recovered() {
        let m = meta::Meta {
            taken: chrono::NaiveDate::from_ymd_opt(2026, 12, 6).and_then(|d| d.and_hms_opt(10, 0, 0)),
            ..Default::default()
        };
        let v = Values { taken: m.taken, name: "DSCF1", orig: "DSCF1", ext: "RAF", meta: &m, event: "", card: "" };
        let tpl = r"D:\Fotos\{date:yyyy}\{date:yyyymmdd}[_{event}]";
        assert_eq!(guess_event(tpl, &v, Path::new(r"D:\Alt\20261206_Weihnachtsmarkt")), "Weihnachtsmarkt");
        assert_eq!(guess_event(tpl, &v, Path::new(r"D:\Alt\20261206")), "");
        assert_eq!(guess_event(tpl, &v, Path::new(r"D:\Alt\20261207_Anderer Tag")), "");
    }

    #[test]
    fn analyze_and_execute() {
        let base = std::env::temp_dir().join(format!("fotosync-reorg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("alt").join("20261206_Markt");
        std::fs::create_dir_all(&old).unwrap();
        // Ohne EXIF -> Dateidatum; wir setzen es fest
        let f = old.join("DSCF0001.JPG");
        std::fs::write(&f, b"jpgdata").unwrap();
        std::fs::write(old.join("DSCF0001.xmp"), b"<xmp/>").unwrap();
        std::fs::write(old.join("DSCF0001.JPG.dop"), b"dop").unwrap();
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_796_550_000);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(t).unwrap();
        let mut c = cfg();
        c.photo_folder = format!(r"{}\neu\{{date:yyyymmdd}}[_{{event}}]", base.display());
        let a = analyze(&base.join("alt"), &c, true, |_, _| {}).unwrap();
        assert_eq!(a.total, 1);
        assert_eq!(a.moves.len(), 1, "{a:?}");
        assert_eq!(a.moves[0].event, "Markt");
        let rep = execute(&a, true, |_, _, _| {});
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let dest = &a.moves[0].dest;
        assert!(dest.exists());
        assert!(dest.to_string_lossy().contains("_Markt"));
        assert_eq!(rep.sidecars, 2);
        assert!(!old.exists(), "leerer Ordner entfernt");
        // Zweiter Lauf: alles korrekt
        let a2 = analyze(&base.join("neu"), &c, true, |_, _| {}).unwrap();
        assert_eq!((a2.correct, a2.moves.len()), (1, 0));
        let _ = std::fs::remove_file(&rep.log_file);
        let _ = std::fs::remove_dir_all(&base);
    }
}
