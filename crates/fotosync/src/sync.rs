//! Planen, Kopieren, Verifizieren und Löschen.
//!
//! Sicherheitskonzept für das Löschen:
//! 1. Beim Kopieren wird der BLAKE3-Hash der gelesenen Quelldaten berechnet.
//! 2. Die Zieldatei wird mit `FlushFileBuffers` auf die Platte geschrieben und
//!    danach ungepuffert (`FILE_FLAG_NO_BUFFERING`, am Windows-Cache vorbei)
//!    erneut gelesen. Nur bei identischem Hash wird sie unter dem endgültigen
//!    Namen abgelegt.
//! 3. Direkt vor dem Löschen werden Quelle *und* Ziel noch einmal ungepuffert
//!    gelesen und mit dem Hash verglichen; auch Größe und Änderungszeit der
//!    Quelle müssen unverändert sein. Bei jeder Abweichung oder jedem Fehler
//!    bleibt die Datei auf der Karte.

use std::collections::HashSet;
use std::fs::File;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context, Result};

use crate::card::SourceFile;
use crate::config::Config;
use fotocore::meta;
use fotocore::naming::{self, Values};

const CHUNK: usize = 4 * 1024 * 1024;
#[cfg(windows)]
const ALIGN: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct PlanItem {
    pub src: PathBuf,
    pub size: u64,
    pub dest: PathBuf,
    pub date_source: &'static str,
}

/// Erstellt aus den Quelldateien die Zielpfade.
pub fn plan(files: &[SourceFile], cfg: &Config, event: &str, card_name: &str) -> Result<Vec<PlanItem>> {
    let patterns = naming::compile_patterns(&cfg.remove_patterns).map_err(|e| anyhow!(e))?;
    let mut used: HashSet<String> = HashSet::new();
    let mut items = Vec::with_capacity(files.len());
    for f in files {
        let m = meta::read(&f.path, f.is_video);
        let orig = f.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = f.path.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = naming::clean_name(&orig, &patterns);
        let v = Values { taken: m.taken, name: &name, orig: &orig, ext: &ext, meta: &m, event, card: card_name };
        let folder_tpl = if f.is_video { &cfg.video_folder } else { &cfg.photo_folder };
        let folder = naming::tidy_path(&naming::render(folder_tpl, &v).map_err(|e| anyhow!("Zielordner: {e}"))?);
        let mut stem = naming::render(&cfg.file_name, &v).map_err(|e| anyhow!("Dateiname: {e}"))?;
        if stem.trim().is_empty() {
            stem = orig.clone();
        }
        // Doppelte Zielnamen innerhalb desselben Syncs vermeiden
        let mut dest = PathBuf::from(&folder).join(format!("{stem}.{ext}"));
        let mut n = 1;
        while !used.insert(dest.to_string_lossy().to_lowercase()) {
            dest = PathBuf::from(&folder).join(format!("{stem}_{n}.{ext}"));
            n += 1;
        }
        items.push(PlanItem { src: f.path.clone(), size: f.size, dest, date_source: m.source });
    }
    Ok(items)
}

#[derive(Debug, Clone)]
pub enum Outcome {
    /// Neu kopiert und verifiziert.
    Copied { dest: PathBuf, hash: blake3::Hash },
    /// Identische Datei war bereits vorhanden.
    AlreadyPresent { dest: PathBuf, hash: blake3::Hash },
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ItemResult {
    pub src: PathBuf,
    pub size: u64,
    pub src_modified: Option<SystemTime>,
    pub outcome: Outcome,
}

impl ItemResult {
    pub fn verified(&self) -> Option<(&Path, blake3::Hash)> {
        match &self.outcome {
            Outcome::Copied { dest, hash } | Outcome::AlreadyPresent { dest, hash } => Some((dest, *hash)),
            Outcome::Failed(_) => None,
        }
    }
}

pub struct Progress<'a> {
    pub file_index: usize,
    pub file_count: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: &'a str,
    /// Zielpfad der aktuellen Datei.
    pub dest: &'a str,
}

/// Führt den Plan aus. `progress` wird regelmäßig aufgerufen.
pub fn execute(plan: &[PlanItem], cancel: &AtomicBool, mut progress: impl FnMut(&Progress)) -> Vec<ItemResult> {
    let bytes_total: u64 = plan.iter().map(|p| p.size).sum();
    let mut bytes_done = 0u64;
    let mut results = Vec::with_capacity(plan.len());
    for (i, item) in plan.iter().enumerate() {
        let name = item.src.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let dest = item.dest.to_string_lossy().to_string();
        let src_modified = std::fs::metadata(&item.src).and_then(|m| m.modified()).ok();
        if cancel.load(Ordering::SeqCst) {
            results.push(ItemResult { src: item.src.clone(), size: item.size, src_modified, outcome: Outcome::Failed(fotocore::tr!("abgebrochen").into()) });
            continue;
        }
        let base = bytes_done;
        let outcome = match copy_one(item, cancel, |b| {
            progress(&Progress { file_index: i, file_count: plan.len(), bytes_done: base + b, bytes_total, current: &name, dest: &dest })
        }) {
            Ok(o) => o,
            Err(e) => {
                log::error!("{}: {e:#}", item.src.display());
                Outcome::Failed(format!("{e:#}"))
            }
        };
        match &outcome {
            Outcome::Copied { dest, .. } => log::info!("kopiert {} -> {}", item.src.display(), dest.display()),
            Outcome::AlreadyPresent { dest, .. } => log::info!("bereits vorhanden {} = {}", item.src.display(), dest.display()),
            Outcome::Failed(_) => {}
        }
        bytes_done += item.size;
        progress(&Progress { file_index: i + 1, file_count: plan.len(), bytes_done, bytes_total, current: &name, dest: &dest });
        results.push(ItemResult { src: item.src.clone(), size: item.size, src_modified, outcome });
    }
    results
}

fn copy_one(item: &PlanItem, cancel: &AtomicBool, mut progress: impl FnMut(u64)) -> Result<Outcome> {
    let dir = item.dest.parent().context("Zielpfad ohne Ordner")?;
    std::fs::create_dir_all(dir).with_context(|| format!("Ordner {} anlegen", dir.display()))?;

    // Existiert der Zielname schon? Identisch -> übernehmen, sonst Suffix _1, _2 ...
    let stem = item.dest.file_stem().unwrap().to_string_lossy().to_string();
    let ext = item.dest.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let mut dest = item.dest.clone();
    let mut src_hash: Option<blake3::Hash> = None;
    for n in 1.. {
        if !dest.exists() {
            break;
        }
        let existing_len = std::fs::metadata(&dest)?.len();
        if existing_len == item.size {
            let sh = match src_hash {
                Some(h) => h,
                None => {
                    let h = hash_file(&item.src, false)?;
                    src_hash = Some(h);
                    h
                }
            };
            if hash_file(&dest, true)? == sh {
                progress(item.size);
                return Ok(Outcome::AlreadyPresent { dest, hash: sh });
            }
        }
        dest = dir.join(format!("{stem}_{n}.{ext}"));
    }

    let tmp = dir.join(format!(".{}.fotosync-part", dest.file_name().unwrap().to_string_lossy()));
    let result = (|| -> Result<blake3::Hash> {
        let mut src = File::open(&item.src).context("Quelle öffnen")?;
        let src_md = src.metadata()?;
        let mut out = File::create(&tmp).context("Zieldatei anlegen")?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::SeqCst) {
                bail!("abgebrochen");
            }
            let n = src.read(&mut buf).context("Quelle lesen")?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).context("Ziel schreiben")?;
            done += n as u64;
            progress(done);
        }
        if done != src_md.len() {
            bail!("Quelle hat sich während des Kopierens verändert");
        }
        out.sync_all().context("Ziel auf Platte schreiben")?;
        copy_times(&src_md, &out);
        out.sync_all()?;
        drop(out);
        let hash = hasher.finalize();
        if let Some(h) = src_hash {
            if h != hash {
                bail!("Quelle liefert beim zweiten Lesen andere Daten");
            }
        }
        let check = hash_file(&tmp, true).context("Ziel verifizieren")?;
        if check != hash {
            bail!("Verifikation fehlgeschlagen: Zieldatei weicht von der Quelle ab");
        }
        move_no_replace(&tmp, &dest)?;
        Ok(hash)
    })();
    match result {
        Ok(hash) => Ok(Outcome::Copied { dest, hash }),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Überträgt Erstell-, Änderungs- und Zugriffszeit.
fn copy_times(src: &std::fs::Metadata, dest: &File) {
    #[cfg(windows)]
    use std::os::windows::fs::FileTimesExt;
    let mut times = std::fs::FileTimes::new();
    if let Ok(t) = src.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = src.accessed() {
        times = times.set_accessed(t);
    }
    #[cfg(windows)]
    if let Ok(t) = src.created() {
        times = times.set_created(t);
    }
    if let Err(e) = dest.set_times(times) {
        log::warn!("Zeitstempel setzen: {e}");
    }
}

#[cfg(windows)]
fn move_no_replace(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("Umbenennen nach {}", to.display()));
    }
    Ok(())
}

/// macOS/Linux: `hard_link` + `remove_file` schlägt fehl, wenn das Ziel existiert
/// (wie `MoveFileExW` ohne REPLACE_EXISTING).
#[cfg(not(windows))]
fn move_no_replace(from: &Path, to: &Path) -> Result<()> {
    std::fs::hard_link(from, to).with_context(|| format!("Umbenennen nach {}", to.display()))?;
    std::fs::remove_file(from).with_context(|| format!("{} entfernen", from.display()))?;
    if let Some(d) = to.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Berechnet den Hash einer Datei. Mit `unbuffered` wird am Windows-Dateicache
/// vorbei direkt vom Datenträger gelesen.
/// Auf macOS/Linux wird gepuffert gelesen (siehe `fotocore::os::drop_cache`).
pub fn hash_file(path: &Path, unbuffered: bool) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    #[cfg(not(windows))]
    if unbuffered {
        fotocore::os::drop_cache(path);
    }
    #[cfg(windows)]
    if unbuffered {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
        match OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path) {
            Ok(mut f) => {
                let mut raw = vec![0u8; CHUNK + ALIGN];
                let off = raw.as_ptr().align_offset(ALIGN);
                let buf = &mut raw[off..off + CHUNK];
                loop {
                    let n = f.read(buf).with_context(|| format!("{} lesen", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                }
                return Ok(hasher.finalize());
            }
            Err(e) => log::warn!("{}: ungepuffertes Lesen nicht möglich ({e}), lese gepuffert", path.display()),
        }
    }
    let mut f = File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).with_context(|| format!("{} lesen", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Löscht eine Quelldatei nur, wenn Quelle und Ziel erneut ungepuffert gelesen
/// exakt den beim Kopieren ermittelten Hash ergeben.
pub fn delete_verified(r: &ItemResult) -> Result<()> {
    let (dest, hash) = r.verified().ok_or_else(|| anyhow!("nicht verifiziert"))?;
    let md = std::fs::metadata(&r.src)?;
    if md.len() != r.size || md.modified().ok() != r.src_modified {
        bail!("Quelle hat sich seit dem Kopieren verändert");
    }
    let dmd = std::fs::metadata(dest).with_context(|| format!("Ziel {} fehlt", dest.display()))?;
    if dmd.len() != r.size {
        bail!("Zielgröße stimmt nicht");
    }
    if hash_file(dest, true)? != hash {
        bail!("Ziel stimmt nicht mehr mit Quelle überein");
    }
    if hash_file(&r.src, true)? != hash {
        bail!("Quelle stimmt nicht mit Ziel überein");
    }
    std::fs::remove_file(&r.src).with_context(|| format!("{} löschen", r.src.display()))?;
    log::info!("gelöscht {}", r.src.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_verify_skip_collide_delete() {
        let base = std::env::temp_dir().join(format!("fotosync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join("card");
        std::fs::create_dir_all(&src_dir).unwrap();
        let a = src_dir.join("A.RAF");
        let b = src_dir.join("B.RAF");
        std::fs::write(&a, vec![7u8; 5_000_123]).unwrap();
        std::fs::write(&b, b"other content").unwrap();
        let dest = base.join("out").join("X.RAF");
        let mk = |src: &Path| PlanItem { src: src.to_path_buf(), size: std::fs::metadata(src).unwrap().len(), dest: dest.clone(), date_source: "" };
        let cancel = AtomicBool::new(false);

        // 1. Kopieren
        let r = execute(&[mk(&a)], &cancel, |_| {});
        assert!(matches!(r[0].outcome, Outcome::Copied { .. }), "{:?}", r[0].outcome);
        assert_eq!(std::fs::read(&dest).unwrap(), std::fs::read(&a).unwrap());
        assert_eq!(std::fs::metadata(&dest).unwrap().modified().unwrap(), std::fs::metadata(&a).unwrap().modified().unwrap());
        // 2. Nochmal: bereits vorhanden
        let r2 = execute(&[mk(&a)], &cancel, |_| {});
        assert!(matches!(r2[0].outcome, Outcome::AlreadyPresent { .. }));
        // 3. Anderer Inhalt, gleicher Zielname -> _1
        let r3 = execute(&[mk(&b)], &cancel, |_| {});
        match &r3[0].outcome {
            Outcome::Copied { dest: d, .. } => assert!(d.ends_with("X_1.RAF")),
            o => panic!("{o:?}"),
        }
        // 4. Löschen verweigert, wenn das Ziel verändert wurde
        std::fs::write(base.join("out").join("X_1.RAF"), b"other contenT").unwrap();
        assert!(delete_verified(&r3[0]).is_err());
        assert!(b.exists());
        // 5. Löschen nach Verifikation
        delete_verified(&r[0]).unwrap();
        assert!(!a.exists());
        // keine Restdateien
        let leftovers: Vec<_> = std::fs::read_dir(base.join("out")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with("part")).collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Eigener leerer Testordner je Test (im Temp-Verzeichnis, nie echte Daten).
    fn test_dir(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("fotosync-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn item(src: &Path, dest: &Path) -> PlanItem {
        PlanItem { src: src.to_path_buf(), size: std::fs::metadata(src).unwrap().len(), dest: dest.to_path_buf(), date_source: "" }
    }

    fn part_files(dir: &Path) -> usize {
        std::fs::read_dir(dir).map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().ends_with("fotosync-part")).count()).unwrap_or(0)
    }

    /// Kopiert `src` nach `dest` und gibt das (verifizierte) Ergebnis zurück.
    fn copied(src: &Path, dest: &Path) -> ItemResult {
        let r = execute(&[item(src, dest)], &AtomicBool::new(false), |_| {}).remove(0);
        assert!(matches!(r.outcome, Outcome::Copied { .. }), "{:?}", r.outcome);
        r
    }

    fn set_mtime(path: &Path, t: SystemTime) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn delete_refused_when_source_changed_size() {
        let base = test_dir("del-size");
        let src = base.join("A.JPG");
        std::fs::write(&src, b"original").unwrap();
        let r = copied(&src, &base.join("out").join("A.JPG"));
        std::fs::write(&src, b"original + mehr").unwrap();
        let e = delete_verified(&r).unwrap_err();
        assert!(format!("{e:#}").contains("verändert"), "{e:#}");
        assert!(src.exists(), "Quelle muss auf der Karte bleiben");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn delete_refused_when_source_content_differs() {
        // Gleiche Größe und Änderungszeit, aber anderer Inhalt: nur der Hash-Vergleich merkt es
        let base = test_dir("del-content");
        let src = base.join("A.JPG");
        std::fs::write(&src, b"ABCDEFGH").unwrap();
        let r = copied(&src, &base.join("out").join("A.JPG"));
        let t = std::fs::metadata(&src).unwrap().modified().unwrap();
        std::fs::write(&src, b"ABCDEFGX").unwrap();
        set_mtime(&src, t);
        let e = delete_verified(&r).unwrap_err();
        assert!(format!("{e:#}").contains("Quelle stimmt nicht"), "{e:#}");
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn delete_refused_when_dest_truncated_or_missing() {
        let base = test_dir("del-dest");
        let src = base.join("A.JPG");
        std::fs::write(&src, vec![3u8; 10_000]).unwrap();
        let dest = base.join("out").join("A.JPG");
        let r = copied(&src, &dest);
        // Ziel abgeschnitten
        std::fs::write(&dest, vec![3u8; 9_999]).unwrap();
        let e = delete_verified(&r).unwrap_err();
        assert!(format!("{e:#}").contains("Zielgröße"), "{e:#}");
        assert!(src.exists());
        // Ziel fehlt
        std::fs::remove_file(&dest).unwrap();
        let e = delete_verified(&r).unwrap_err();
        assert!(format!("{e:#}").contains("fehlt"), "{e:#}");
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn delete_refused_without_verified_copy() {
        let base = test_dir("del-failed");
        let src = base.join("A.JPG");
        std::fs::write(&src, b"x").unwrap();
        let r = ItemResult { src: src.clone(), size: 1, src_modified: None, outcome: Outcome::Failed("Test".into()) };
        assert!(delete_verified(&r).is_err());
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cancel_before_start_copies_nothing() {
        let base = test_dir("cancel-before");
        let src = base.join("A.RAF");
        std::fs::write(&src, b"daten").unwrap();
        let dest = base.join("out").join("A.RAF");
        let r = execute(&[item(&src, &dest)], &AtomicBool::new(true), |_| {});
        assert!(matches!(&r[0].outcome, Outcome::Failed(m) if m.contains("abgebrochen")), "{:?}", r[0].outcome);
        assert!(r[0].verified().is_none(), "abgebrochen darf nie als verifiziert gelten");
        assert!(!dest.exists());
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cancel_during_copy_leaves_no_partial_file() {
        let base = test_dir("cancel-during");
        let src = base.join("BIG.RAF");
        // größer als ein Lese-Block, damit nach dem ersten Block abgebrochen wird
        std::fs::write(&src, vec![5u8; CHUNK * 2 + 123]).unwrap();
        let out = base.join("out");
        let dest = out.join("BIG.RAF");
        let cancel = AtomicBool::new(false);
        let r = execute(&[item(&src, &dest)], &cancel, |p| {
            if p.bytes_done > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        assert!(matches!(&r[0].outcome, Outcome::Failed(m) if m.contains("abgebrochen")), "{:?}", r[0].outcome);
        assert!(!dest.exists(), "kein halb kopiertes Ziel unter dem endgültigen Namen");
        assert_eq!(part_files(&out), 0, "Teil-Datei wird aufgeräumt");
        assert!(src.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_source_fails_cleanly() {
        let base = test_dir("missing-src");
        let src = base.join("A.RAF");
        std::fs::write(&src, b"daten").unwrap();
        let it = item(&src, &base.join("out").join("A.RAF"));
        std::fs::remove_file(&src).unwrap();
        let r = execute(&[it], &AtomicBool::new(false), |_| {});
        assert!(matches!(&r[0].outcome, Outcome::Failed(m) if m.contains("Quelle")), "{:?}", r[0].outcome);
        assert_eq!(part_files(&base.join("out")), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn same_size_different_content_gets_suffix() {
        // Zielname belegt, gleich groß, aber anderer Inhalt: nie überschreiben, sondern _1
        let base = test_dir("same-size");
        let out = base.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let existing = out.join("X.JPG");
        std::fs::write(&existing, b"AAAAAAAA").unwrap();
        let src = base.join("X.JPG");
        std::fs::write(&src, b"BBBBBBBB").unwrap();
        let r = copied(&src, &existing);
        match &r.outcome {
            Outcome::Copied { dest, .. } => assert!(dest.ends_with("X_1.JPG"), "{}", dest.display()),
            o => panic!("{o:?}"),
        }
        assert_eq!(std::fs::read(&existing).unwrap(), b"AAAAAAAA", "vorhandene Datei bleibt unverändert");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn plan_builds_targets_and_avoids_duplicates() {
        let base = test_dir("plan");
        let card = base.join("DCIM");
        std::fs::create_dir_all(card.join("100_FUJI")).unwrap();
        std::fs::create_dir_all(card.join("101_FUJI")).unwrap();
        let mk = |rel: &str, video: bool| {
            let p = card.join(rel);
            std::fs::write(&p, b"x").unwrap();
            SourceFile { path: p, size: 1, is_video: video }
        };
        let files = vec![
            mk(r"100_FUJI\DSCF0001.RAF", false),
            mk(r"100_FUJI\DSCF0001.JPG", false),
            // gleicher Name auf einem anderen Kartenordner (Zähler übergelaufen)
            mk(r"101_FUJI\DSCF0001.JPG", false),
            mk(r"100_FUJI\DSCF0002.MOV", true),
        ];
        let root = base.join("ziel");
        let cfg = Config {
            photo_folder: format!(r"{}\Fotos[_{{event}}]", root.display()),
            video_folder: format!(r"{}\Videos", root.display()),
            file_name: "{name}".into(),
            remove_patterns: Vec::new(),
            ..Config::default()
        };
        let plan = plan(&files, &cfg, "Urlaub", "Karte").unwrap();
        let dests: Vec<PathBuf> = plan.iter().map(|p| p.dest.clone()).collect();
        let fotos = root.join("Fotos_Urlaub");
        assert_eq!(dests[0], fotos.join("DSCF0001.RAF"));
        assert_eq!(dests[1], fotos.join("DSCF0001.JPG"), "RAF und JPG einer Aufnahme behalten den gleichen Namen");
        assert_eq!(dests[2], fotos.join("DSCF0001_1.JPG"), "doppelter Zielname bekommt _1");
        assert_eq!(dests[3], root.join("Videos").join("DSCF0002.MOV"));
        assert!(plan.iter().all(|p| p.size == 1));

        // ohne Ereignis entfällt der optionale Teil; leerer Dateiname fällt auf den Originalnamen zurück
        let cfg2 = Config { file_name: "[{event}]".into(), ..cfg };
        let plan2 = super::plan(&files[..1], &cfg2, "", "Karte").unwrap();
        assert_eq!(plan2[0].dest, root.join("Fotos").join("DSCF0001.RAF"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Minimales TIFF-RAW (NEF/NRW): IFD0 mit Hersteller/Modell und EXIF-IFD mit Aufnahmedatum.
    fn tiny_raw(date: &str) -> Vec<u8> {
        let ifd = |entries: &[(u16, u16, u32, u32)]| {
            let mut v = (entries.len() as u16).to_le_bytes().to_vec();
            for &(t, ty, c, val) in entries {
                v.extend(t.to_le_bytes());
                v.extend(ty.to_le_bytes());
                v.extend(c.to_le_bytes());
                v.extend(val.to_le_bytes());
            }
            v.extend(0u32.to_le_bytes());
            v
        };
        let date = format!("{date}\0");
        let (ifd0, exif) = (8u32, 8 + 2 + 3 * 12 + 4);
        let strings = exif + 2 + 12 + 4;
        let (make, model) = ("NIKON CORPORATION\0", "NIKON Z 6\0");
        let mut f = vec![b'I', b'I', 42, 0];
        f.extend(ifd0.to_le_bytes());
        f.extend(ifd(&[(0x010F, 2, make.len() as u32, strings), (0x0110, 2, model.len() as u32, strings + make.len() as u32), (0x8769, 4, 1, exif)]));
        f.extend(ifd(&[(0x9003, 2, date.len() as u32, strings + (make.len() + model.len()) as u32)]));
        f.extend(make.as_bytes());
        f.extend(model.as_bytes());
        f.extend(date.as_bytes());
        f
    }

    /// Nikon-Karte: NEF/NRW werden erkannt, das Aufnahmedatum kommt aus dem RAW, NEF und JPG
    /// derselben Aufnahme behalten denselben Namen.
    #[test]
    fn nikon_card_scan_and_plan() {
        let base = test_dir("nikon");
        let dir = base.join("DCIM").join("100NCZ_6");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DSC_0001.NEF"), tiny_raw("2025:07:14 10:11:12")).unwrap();
        std::fs::write(dir.join("DSC_0002.NRW"), tiny_raw("2025:07:14 10:12:00")).unwrap();
        std::fs::write(dir.join("notiz.txt"), b"x").unwrap();
        let root = base.join("ziel");
        let cfg = Config { photo_folder: format!(r"{}\{{date:yyyy}}\{{camera}}", root.display()), file_name: "{date:yyyymmdd}_{date:hhnnss}_{name}".into(), ..Config::default() };
        let files = crate::card::scan(&base.to_string_lossy(), &cfg);
        let names: Vec<String> = files.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["DSC_0001.NEF", "DSC_0002.NRW"]);
        let plan = plan(&files, &cfg, "", "").unwrap();
        assert_eq!(plan[0].dest, root.join("2025").join("NIKON Z 6").join("20250714_101112_DSC_0001.NEF"));
        assert_eq!(plan[0].date_source, "EXIF");
        assert_eq!(plan[1].dest.file_name().unwrap(), "20250714_101200_DSC_0002.NRW");
        let _ = std::fs::remove_dir_all(&base);
    }
}
