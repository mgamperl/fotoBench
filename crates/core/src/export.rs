//! Album in einen Ordner exportieren – **nur kopieren**, die Originale bleiben unverändert.
//!
//! Ablauf:
//! 1. [`album_shots`] liest die Aufnahmen eines Albums aus der Library. Ausgeblendete Aufnahmen
//!    ([`crate::hidden`]) nicht, NSFW-markierte nur, wenn sie nicht ausgeblendet
//!    sind – exportiert wird also genau, was die Ansicht zeigt.
//! 2. [`plan`] wählt je Aufnahme die Dateien nach [`Options`] (JPG/RAW, Ersatz bei fehlendem
//!    Format, Videos, XMP- und weitere Sidecars) und vergibt Zielnamen: gleiche Namen aus
//!    verschiedenen Quellordnern und schon im Ziel liegende Dateien bekommen ein Suffix `_2`,
//!    `_3` … für die **ganze Aufnahme** samt Sidecars (`DSCF0001_2.JPG`, `DSCF0001_2.RAF`,
//!    `DSCF0001_2.xmp`). Gleich große Dateien mit gleicher Änderungszeit gelten wahlweise
//!    als schon exportiert ([`Existing::Skip`]).
//! 3. [`run`] kopiert (im Hintergrund-Thread des Aufrufers), legt Zieldateien nur neu an
//!    (`create_new` – nie überschreiben), prüft jede Kopie per BLAKE3 gegen die beim Lesen
//!    berechnete Prüfsumme und übernimmt Änderungs-, Zugriffs- und (Windows) Erstellzeit.
//!    Eine fehlerhafte Kopie wird wieder entfernt (es ist ja unsere eigene neue Datei).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::album::{Album, AlbumKind, Query};
use crate::group::{kind_of, Kind};

/// Eine Aufnahme des Albums: Ordner, Name ohne Endung, Dateien laut Library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shot {
    pub folder: PathBuf,
    pub stem: String,
    pub files: Vec<PathBuf>,
}

/// Welche Bildformate exportiert werden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Formats {
    /// JPG und RAW (RAF, NEF, CR3 …), was davon vorhanden ist
    #[default]
    JpgRaw,
    /// nur JPG
    Jpg,
    /// nur RAW
    Raw,
    /// alle Dateien der Aufnahme (auch HIF, PNG …)
    All,
}

impl Formats {
    pub const CHOICES: [Formats; 4] = [Formats::JpgRaw, Formats::Jpg, Formats::Raw, Formats::All];

    /// Bezeichnung in der Oberflächensprache.
    pub fn label(self) -> &'static str {
        match self {
            Formats::JpgRaw => "JPG + RAW",
            Formats::Jpg => crate::tr!("nur JPG"),
            Formats::Raw => crate::tr!("nur RAW"),
            Formats::All => crate::tr!("alle Formate"),
        }
    }

    /// Erklärung (Tooltip) in der Oberflächensprache.
    pub fn hint(self) -> &'static str {
        match self {
            Formats::JpgRaw => crate::tr!("JPG und RAW-Datei (RAF, NEF, CR3 …) jeder Aufnahme, soweit vorhanden"),
            Formats::Jpg => crate::tr!("Nur die JPG-Datei jeder Aufnahme"),
            Formats::Raw => crate::tr!("Nur die RAW-Datei (RAF, NEF, CR3 …) jeder Aufnahme"),
            Formats::All => crate::tr!("Alle Dateien jeder Aufnahme, auch HIF/HEIF, PNG und TIFF"),
        }
    }
}

/// Umgang mit Dateien, die im Zielordner schon liegen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Existing {
    /// Gleich große Datei mit gleicher Änderungszeit = schon exportiert, überspringen;
    /// andere gleichnamige Dateien bekommen ein Suffix
    #[default]
    Skip,
    /// Immer daneben legen (Suffix `_2`, `_3` …)
    Rename,
}

/// Export-Optionen (fotoLib merkt sich die zuletzt benutzten in seinen Einstellungen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub formats: Formats,
    /// Fehlt einer Aufnahme das gewählte Format, ein anderes nehmen (nur JPG → HIF/RAW,
    /// nur RAW → JPG …); sonst wird die Aufnahme übersprungen
    pub substitute: bool,
    pub videos: bool,
    /// XMP-Sidecars (Bewertung, Stichwörter, Gesichter)
    pub xmp: bool,
    /// weitere Sidecars (DxO `.dop`, RawTherapee `.pp3`, Greycard `.gcd`)
    pub sidecars: bool,
    pub existing: Existing,
}

impl Default for Options {
    fn default() -> Self {
        Options { formats: Formats::JpgRaw, substitute: true, videos: true, xmp: true, sidecars: false, existing: Existing::Skip }
    }
}

/// Art einer exportierten Datei.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Photo,
    Video,
    Xmp,
    Sidecar,
}

/// Eine zu kopierende Datei.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub src: PathBuf,
    /// Ziel relativ zum Zielordner (meist nur der Dateiname, Greycards in `.greycard\`)
    pub rel: PathBuf,
    pub size: u64,
    pub role: Role,
}

/// Ergebnis der Planung – Grundlage für die Zusammenfassung vor dem Start.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub target: PathBuf,
    pub items: Vec<Item>,
    /// Aufnahmen im Album
    pub shots: usize,
    /// davon exportiert (mindestens eine Datei kopiert oder schon vorhanden)
    pub exported_shots: usize,
    /// Videos darunter
    pub videos: usize,
    /// zu kopierende Bytes
    pub bytes: u64,
    /// Aufnahmen, denen das gewählte Format fehlt (`Ordner\Name (vorhanden)`)
    pub missing_format: Vec<String>,
    /// davon mit Ersatzformat exportiert
    pub substituted: usize,
    /// Aufnahmen, die unter neuem Namen (Suffix) im Ziel landen
    pub renamed: usize,
    /// Dateien, die schon im Ziel liegen und übersprungen werden
    pub already: usize,
    /// Dateien laut Library, die auf der Platte fehlen
    pub unreachable: Vec<PathBuf>,
    /// Freier Platz am Ziel (falls ermittelbar)
    pub free: Option<u64>,
}

impl Plan {
    /// Reicht der Platz am Ziel (mit 1 % bzw. mind. 50 MB Reserve)?
    pub fn space_ok(&self) -> bool {
        self.free.is_none_or(|f| f >= self.bytes + (self.bytes / 100).max(50 << 20))
    }

    pub fn files(&self, role: Role) -> usize {
        self.items.iter().filter(|i| i.role == role).count()
    }
}

/// Fortschritt beim Kopieren.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
}

/// Ergebnis des Kopierens.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub copied: usize,
    pub bytes: u64,
    /// schon im Ziel (laut Plan übersprungen)
    pub skipped: usize,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

// ---------------------------------------------------------------------------
// Aufnahmen des Albums
// ---------------------------------------------------------------------------

/// Aufnahmen eines Albums in Aufnahmezeit-Reihenfolge. `reveal`: ausgeblendete Inhalte mitnehmen (sonst
/// bleiben ausgeblendete Ordner/Alben außen vor, ein ausgeblendetes Album ist ein Fehler); `hide_nsfw`: wie
/// „NSFW ausblenden“ in der Ansicht.
pub fn album_shots(conn: &Connection, album: &Album, reveal: bool, hide_nsfw: bool) -> Result<Vec<Shot>> {
    if album.hidden && !reveal {
        bail!("Album „{}“ ist ausgeblendet", album.name);
    }
    let (qcond, qargs) = match album.kind {
        AlbumKind::Static => Query::default().sql_nsfw(true, hide_nsfw),
        AlbumKind::Dynamic => album.query.sql_nsfw(true, hide_nsfw),
    };
    let member = match album.kind {
        AlbumKind::Static => format!("EXISTS (SELECT 1 FROM album_items x WHERE x.album_id = {} AND x.folder = f.folder AND x.stem = f.stem)", album.id),
        AlbumKind::Dynamic => "1".into(),
    };
    let sql = format!(
        "SELECT f.folder, f.stem, f.path FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         WHERE f.kind IN ('raw','jpeg','heif','png','video') AND {member} AND {} AND {qcond}
         ORDER BY f.taken, f.folder, f.stem, f.path",
        crate::hidden::group_visible_sql("f", reveal)
    );
    let mut st = conn.prepare(&sql)?;
    let mut rows = st.query(rusqlite::params_from_iter(qargs))?;
    let mut shots: Vec<Shot> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    while let Some(r) = rows.next()? {
        let (folder, stem, path): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let i = *index.entry((folder.to_lowercase(), stem.to_lowercase())).or_insert_with(|| {
            shots.push(Shot { folder: PathBuf::from(&folder), stem: stem.clone(), files: Vec::new() });
            shots.len() - 1
        });
        shots[i].files.push(PathBuf::from(path));
    }
    Ok(shots)
}

// ---------------------------------------------------------------------------
// Planung
// ---------------------------------------------------------------------------

/// Wählt die Bilddateien einer Aufnahme (ohne Videos). Gibt (Dateien, Format fehlte, Ersatz) zurück.
fn pick_photos(photos: &[PathBuf], opts: &Options) -> (Vec<PathBuf>, bool, bool) {
    let of = |k: &[Kind]| -> Vec<PathBuf> { photos.iter().filter(|p| kind_of(p).is_some_and(|x| k.contains(&x))).cloned().collect() };
    let (jpg, raw, other) = (of(&[Kind::Jpeg]), of(&[Kind::Raw]), of(&[Kind::Raster, Kind::Heif]));
    // Ersatz in der Reihenfolge der Nähe zum gewünschten Format
    let first = |lists: [&Vec<PathBuf>; 2]| lists.into_iter().find(|l| !l.is_empty()).cloned().unwrap_or_default();
    let (wanted, fallback) = match opts.formats {
        Formats::All => return (photos.to_vec(), false, false),
        Formats::JpgRaw => ([jpg, raw].concat(), other.clone()),
        Formats::Jpg => (jpg, first([&other, &raw])),
        Formats::Raw => (raw, first([&jpg, &other])),
    };
    if !wanted.is_empty() || photos.is_empty() {
        return (wanted, false, false);
    }
    if opts.substitute && !fallback.is_empty() { (fallback, true, true) } else { (Vec::new(), true, false) }
}

/// Sidecars einer Datei, getrennt nach XMP und weiteren.
fn sidecars_of(file: &Path, opts: &Options) -> Vec<(PathBuf, Role)> {
    crate::group::sidecars(file, true)
        .into_iter()
        .filter_map(|p| {
            let xmp = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
            match (xmp, opts.xmp, opts.sidecars) {
                (true, true, _) => Some((p, Role::Xmp)),
                (false, _, true) => Some((p, Role::Sidecar)),
                _ => None,
            }
        })
        .collect()
}

/// Zielpfad (relativ) einer Datei der Aufnahme `stem` unter dem neuen Namen `new_stem`:
/// `DSCF0001.RAF` → `DSCF0001_2.RAF`, `DSCF0001.RAF.xmp` → `DSCF0001_2.RAF.xmp`,
/// Greycards in `.greycard\` bleiben dort.
fn dest_rel(src: &Path, stem: &str, new_stem: &str) -> PathBuf {
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let name = match name.get(..stem.len()) {
        Some(head) if head.eq_ignore_ascii_case(stem) => format!("{new_stem}{}", &name[stem.len()..]),
        _ => name,
    };
    let in_greycard = src.parent().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case(crate::greycard::HIDDEN_FOLDER));
    if in_greycard { Path::new(crate::greycard::HIDDEN_FOLDER).join(name) } else { PathBuf::from(name) }
}

/// Liegt am Ziel schon dieselbe Datei (gleiche Größe, Änderungszeit auf 2 s genau – FAT)?
fn same_file(src: &std::fs::Metadata, dest: &Path) -> bool {
    let Ok(d) = std::fs::metadata(dest) else { return false };
    let secs = |m: &std::fs::Metadata| m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
    d.is_file() && d.len() == src.len() && matches!((secs(src), secs(&d)), (Some(a), Some(b)) if (a - b).abs() <= 2)
}

/// Plant den Export der Aufnahmen nach `target`. Liest nur Metadaten der Dateien.
pub fn plan(shots: &[Shot], target: &Path, opts: &Options) -> Result<Plan> {
    if target.as_os_str().is_empty() {
        bail!("Kein Zielordner gewählt");
    }
    if target.exists() && !target.is_dir() {
        bail!("{} ist kein Ordner", target.display());
    }
    // Ziel im Quellordner: Kopien landeten mitten in der Library (oder neben den Originalen)
    if shots.iter().any(|s| crate::library::path_under(target, &s.folder)) {
        bail!("Der Zielordner ist ein Ordner mit Fotos des Albums (oder liegt darin) – bitte einen anderen Ordner wählen");
    }
    let mut plan = Plan { target: target.to_path_buf(), shots: shots.len(), free: crate::relocate::free_space(target), ..Plan::default() };
    // schon vergebene Zielpfade (klein geschrieben)
    let mut used: HashSet<String> = HashSet::new();
    let key = |rel: &Path| rel.to_string_lossy().to_lowercase();
    for shot in shots {
        let mut present = Vec::new();
        for f in &shot.files {
            if f.is_file() {
                present.push(f.clone());
            } else {
                plan.unreachable.push(f.clone());
            }
        }
        let (videos, photos): (Vec<PathBuf>, Vec<PathBuf>) = present.into_iter().partition(|p| crate::group::is_video(p));
        let (chosen, missing, substituted) = pick_photos(&photos, opts);
        if missing {
            let have: Vec<String> = photos.iter().map(|p| crate::group::ext_label(p)).collect();
            plan.missing_format.push(format!("{} ({})", shot.folder.join(&shot.stem).display(), if have.is_empty() { "nichts".into() } else { have.join("+") }));
        }
        if substituted {
            plan.substituted += 1;
        }
        let videos = if opts.videos { videos } else { Vec::new() };
        // Dateien samt Sidecars (doppelte, z. B. `<stem>.xmp` von JPG und RAF, nur einmal)
        let mut files: Vec<(PathBuf, Role)> = Vec::new();
        let mut seen = HashSet::new();
        for (f, role) in chosen.iter().map(|f| (f, Role::Photo)).chain(videos.iter().map(|f| (f, Role::Video))) {
            for (p, r) in std::iter::once((f.clone(), role)).chain(sidecars_of(f, opts)) {
                if seen.insert(p.to_string_lossy().to_lowercase()) {
                    files.push((p, r));
                }
            }
        }
        if !files.iter().any(|(_, r)| matches!(r, Role::Photo | Role::Video)) {
            continue;
        }
        let metas: Vec<std::fs::Metadata> = match files.iter().map(|(p, _)| std::fs::metadata(p)).collect::<std::io::Result<_>>() {
            Ok(m) => m,
            Err(_) => {
                plan.unreachable.extend(files.iter().filter(|(p, _)| !p.is_file()).map(|(p, _)| p.clone()));
                continue;
            }
        };
        // Namen suchen, unter dem die ganze Aufnahme ohne Konflikt ins Ziel passt
        let mut n = 1;
        let (new_stem, skip) = loop {
            let cand = if n == 1 { shot.stem.clone() } else { format!("{}_{n}", shot.stem) };
            let rels: Vec<PathBuf> = files.iter().map(|(p, _)| dest_rel(p, &shot.stem, &cand)).collect();
            let mut skip = vec![false; files.len()];
            let ok = rels.iter().enumerate().all(|(i, rel)| {
                if used.contains(&key(rel)) {
                    return false;
                }
                let dest = target.join(rel);
                if !dest.exists() {
                    return true;
                }
                skip[i] = opts.existing == Existing::Skip && same_file(&metas[i], &dest);
                skip[i]
            });
            if ok {
                break (cand, skip);
            }
            n += 1;
            if n > 9999 {
                bail!("Kein freier Name für {} im Ziel", shot.stem);
            }
        };
        if n > 1 {
            plan.renamed += 1;
        }
        plan.exported_shots += 1;
        if files.iter().any(|(_, r)| *r == Role::Video) {
            plan.videos += 1;
        }
        for (i, (src, role)) in files.into_iter().enumerate() {
            let rel = dest_rel(&src, &shot.stem, &new_stem);
            used.insert(key(&rel));
            if skip[i] {
                plan.already += 1;
                continue;
            }
            plan.bytes += metas[i].len();
            plan.items.push(Item { src, rel, size: metas[i].len(), role });
        }
    }
    Ok(plan)
}

// ---------------------------------------------------------------------------
// Kopieren
// ---------------------------------------------------------------------------

/// Kopiert alle Dateien des Plans. `progress` wird laufend aufgerufen (auch innerhalb
/// großer Dateien); `cancel` bricht nach dem aktuellen Block ab.
pub fn run(plan: &Plan, cancel: &AtomicBool, progress: &mut dyn FnMut(&Progress)) -> Report {
    let mut report = Report { skipped: plan.already, ..Report::default() };
    let mut p = Progress { files_total: plan.items.len(), bytes_total: plan.bytes, ..Progress::default() };
    if let Err(e) = std::fs::create_dir_all(&plan.target) {
        report.errors.push(crate::tr!("Zielordner {dir} anlegen: {e}", dir = plan.target.display(), e));
        return report;
    }
    for item in &plan.items {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        p.current = item.rel.to_string_lossy().to_string();
        progress(&p);
        let dest = plan.target.join(&item.rel);
        let base = p.bytes_done;
        let res = copy_verified(&item.src, &dest, cancel, &mut |n| {
            p.bytes_done = base + n;
            progress(&p);
        });
        match res {
            Ok(n) => {
                report.copied += 1;
                report.bytes += n;
                p.bytes_done = base + n;
            }
            Err(e) if cancel.load(Ordering::Relaxed) => {
                log::info!("Export abgebrochen bei {}: {e:#}", item.src.display());
                report.cancelled = true;
                break;
            }
            Err(e) => {
                log::warn!("Export {}: {e:#}", item.src.display());
                report.errors.push(format!("{}: {e:#}", item.src.display()));
                p.bytes_done = base + item.size;
            }
        }
        p.files_done += 1;
        progress(&p);
    }
    log::info!(
        "Export nach {}: {} Dateien kopiert ({}), {} schon vorhanden, {} Fehler{}",
        plan.target.display(),
        report.copied,
        crate::size_text(report.bytes),
        report.skipped,
        report.errors.len(),
        if report.cancelled { ", abgebrochen" } else { "" }
    );
    report
}

/// Kopiert eine Datei nach `dest` (muss neu sein), prüft sie per BLAKE3 und übernimmt die
/// Zeitstempel. Bei Fehler oder Abbruch wird die neue Zieldatei wieder entfernt.
pub fn copy_verified(src: &Path, dest: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<u64> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("Ordner {} anlegen", dir.display()))?;
    }
    let meta = std::fs::metadata(src).context("Quelle lesen")?;
    let mut input = std::fs::File::open(src).context("Quelle öffnen")?;
    // create_new: eine vorhandene Datei wird nie überschrieben
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .with_context(|| format!("{} anlegen (gibt es die Datei schon?)", dest.display()))?;
    let result = (|| -> Result<u64> {
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 4 << 20];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("abgebrochen");
            }
            let n = input.read(&mut buf).context("Quelle lesen")?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).context("Ziel schreiben")?;
            total += n as u64;
            progress(total);
        }
        out.sync_all().context("Ziel schreiben")?;
        set_times(&out, &meta);
        drop(out);
        let mut check = blake3::Hasher::new();
        let mut f = std::fs::File::open(dest).context("Kopie lesen")?;
        std::io::copy(&mut f, &mut check).context("Kopie lesen")?;
        if check.finalize() != hasher.finalize() {
            bail!("Prüfsumme der Kopie stimmt nicht");
        }
        if total != meta.len() {
            bail!("Größe der Kopie ({total}) weicht ab ({})", meta.len());
        }
        Ok(total)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

/// Übernimmt Änderungs-, Zugriffs- und (Windows) Erstellzeit der Quelle.
fn set_times(f: &std::fs::File, meta: &std::fs::Metadata) {
    let mut t = std::fs::FileTimes::new();
    if let Ok(m) = meta.modified() {
        t = t.set_modified(m);
    }
    if let Ok(a) = meta.accessed() {
        t = t.set_accessed(a);
    }
    #[cfg(windows)]
    if let Ok(c) = meta.created() {
        use std::os::windows::fs::FileTimesExt;
        t = t.set_created(c);
    }
    if let Err(e) = f.set_times(t) {
        log::warn!("Zeitstempel übernehmen: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::meta::Meta;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(name: &str) -> Tmp {
        let d = std::env::temp_dir().join(format!("fotocore-export-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Tmp(d)
    }
    fn write(p: &Path, data: &[u8]) -> PathBuf {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
        p.to_path_buf()
    }
    fn shot(folder: &Path, stem: &str, exts: &[&str]) -> Shot {
        Shot {
            folder: folder.to_path_buf(),
            stem: stem.into(),
            files: exts.iter().map(|e| write(&folder.join(format!("{stem}.{e}")), format!("{stem}.{e} in {}", folder.display()).as_bytes())).collect(),
        }
    }
    fn names(plan: &Plan) -> Vec<String> {
        let mut v: Vec<String> = plan.items.iter().map(|i| i.rel.to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn formats_and_substitute() {
        let t = tmp("formats");
        let src = t.0.join("src");
        let shots = vec![shot(&src, "A", &["JPG", "RAF"]), shot(&src, "B", &["RAF"]), shot(&src, "C", &["JPG", "HIF"]), shot(&src, "V", &["MOV"])];
        let target = t.0.join("ziel");
        let p = |formats, substitute, videos| plan(&shots, &target, &Options { formats, substitute, videos, xmp: false, sidecars: false, ..Options::default() }).unwrap();

        let all = p(Formats::JpgRaw, false, true);
        assert_eq!(names(&all), ["A.JPG", "A.RAF", "B.RAF", "C.JPG", "V.MOV"]);
        assert_eq!((all.exported_shots, all.videos, all.missing_format.len()), (4, 1, 0));

        let jpg = p(Formats::Jpg, false, true);
        assert_eq!(names(&jpg), ["A.JPG", "C.JPG", "V.MOV"]);
        assert_eq!(jpg.missing_format.len(), 1);
        assert!(jpg.missing_format[0].ends_with("B (RAF)"));
        // mit Ersatz: B kommt als RAF mit
        let jpg = p(Formats::Jpg, true, false);
        assert_eq!(names(&jpg), ["A.JPG", "B.RAF", "C.JPG"]);
        assert_eq!((jpg.substituted, jpg.videos), (1, 0));

        let raw = p(Formats::Raw, true, true);
        assert_eq!(names(&raw), ["A.RAF", "B.RAF", "C.JPG", "V.MOV"]);
        assert_eq!((raw.missing_format.len(), raw.substituted), (1, 1));

        assert_eq!(names(&p(Formats::All, false, true)), ["A.JPG", "A.RAF", "B.RAF", "C.HIF", "C.JPG", "V.MOV"]);
        assert_eq!(all.bytes, all.items.iter().map(|i| i.size).sum::<u64>());
    }

    #[test]
    fn sidecars_and_name_conflicts() {
        let t = tmp("conflicts");
        let (a, b) = (t.0.join("Karte1"), t.0.join("Karte2"));
        let s1 = shot(&a, "DSCF0001", &["JPG", "RAF"]);
        write(&a.join("DSCF0001.xmp"), b"xmp a");
        write(&a.join("DSCF0001.RAF.dop"), b"dop a");
        write(&a.join(".greycard").join("DSCF0001.RAF.gcd"), b"gcd a");
        let s2 = shot(&b, "DSCF0001", &["JPG", "RAF"]);
        write(&b.join("dscf0001.xmp"), b"xmp b");
        let target = t.0.join("ziel");
        let shots = vec![s1, s2];

        let only_xmp = plan(&shots, &target, &Options { sidecars: false, ..Options::default() }).unwrap();
        assert_eq!(names(&only_xmp), ["DSCF0001.JPG", "DSCF0001.RAF", "DSCF0001.xmp", "DSCF0001_2.JPG", "DSCF0001_2.RAF", "DSCF0001_2.xmp"]);
        assert_eq!(only_xmp.renamed, 1);
        let none = plan(&shots, &target, &Options { xmp: false, sidecars: false, ..Options::default() }).unwrap();
        assert_eq!(none.items.len(), 4);
        let mut full = plan(&shots, &target, &Options { sidecars: true, ..Options::default() }).unwrap();
        assert_eq!(full.files(Role::Sidecar), 2);
        assert!(names(&full).contains(&format!(".greycard{}DSCF0001.RAF.gcd", std::path::MAIN_SEPARATOR)));

        // Kopieren: Inhalt, Zeitstempel, XMP der zweiten Karte unter neuem Namen
        let r = run(&full, &AtomicBool::new(false), &mut |_| {});
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!((r.copied, r.cancelled), (full.items.len(), false));
        assert_eq!(std::fs::read(target.join("DSCF0001_2.xmp")).unwrap(), b"xmp b");
        assert_eq!(std::fs::read(target.join("DSCF0001.RAF.dop")).unwrap(), b"dop a");
        let (m_src, m_dst) = (std::fs::metadata(a.join("DSCF0001.JPG")).unwrap(), std::fs::metadata(target.join("DSCF0001.JPG")).unwrap());
        assert_eq!(m_src.modified().unwrap(), m_dst.modified().unwrap());
        // Originale unverändert
        assert_eq!(std::fs::read(a.join("DSCF0001.xmp")).unwrap(), b"xmp a");

        // Nochmal: alles schon da → nichts zu kopieren
        let again = plan(&shots, &target, &Options { sidecars: true, ..Options::default() }).unwrap();
        assert_eq!((again.items.len(), again.already), (0, full.items.len()));
        // „daneben legen“: neue Namen _3/_4 (… _2 ist ja belegt)
        let beside = plan(&shots, &target, &Options { existing: Existing::Rename, xmp: false, ..Options::default() }).unwrap();
        assert_eq!(names(&beside), ["DSCF0001_3.JPG", "DSCF0001_3.RAF", "DSCF0001_4.JPG", "DSCF0001_4.RAF"]);

        // fremde Datei gleichen Namens im Ziel: nie überschreiben, Aufnahme weicht aus
        let t2 = target.join("neu");
        write(&t2.join("DSCF0001.RAF"), b"etwas anderes");
        let p = plan(&shots[..1], &t2, &Options { xmp: false, ..Options::default() }).unwrap();
        assert_eq!(names(&p), ["DSCF0001_2.JPG", "DSCF0001_2.RAF"]);
        // läge die Datei beim Kopieren plötzlich da: Fehler statt Überschreiben
        full.target = t2.clone();
        full.items.retain(|i| i.rel == Path::new("DSCF0001.RAF"));
        let r = run(&full, &AtomicBool::new(false), &mut |_| {});
        assert_eq!((r.copied, r.errors.len()), (0, 1));
        assert_eq!(std::fs::read(t2.join("DSCF0001.RAF")).unwrap(), b"etwas anderes");
    }

    #[test]
    fn cancel_and_target_checks() {
        let t = tmp("cancel");
        let src = t.0.join("src");
        let shots = vec![shot(&src, "A", &["JPG"]), shot(&src, "B", &["JPG"])];
        assert!(plan(&shots, &src, &Options::default()).is_err());
        assert!(plan(&shots, &src.join("unter"), &Options::default()).is_err());
        let target = t.0.join("ziel");
        let p = plan(&shots, &target, &Options::default()).unwrap();
        let r = run(&p, &AtomicBool::new(true), &mut |_| {});
        assert!(r.cancelled);
        assert_eq!(r.copied, 0);
        // fehlende Datei wird gemeldet, nicht kopiert
        std::fs::remove_file(src.join("B.JPG")).unwrap();
        let p = plan(&shots, &target, &Options::default()).unwrap();
        assert_eq!((p.items.len(), p.unreachable.len()), (1, 1));
    }

    #[test]
    fn album_shots_respect_hidden() {
        let t = tmp("album");
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let (open, hidden) = (t.0.join("offen"), t.0.join("aus"));
        for (dir, n) in [(&open, "A.JPG"), (&open, "A.RAF"), (&hidden, "B.JPG")] {
            let p = write(&dir.join(n), b"x");
            lib.upsert_file(&p, &Meta::default(), n, None).unwrap();
        }
        let id = crate::album::create(&lib.conn, "Export", None).unwrap();
        let items = [(open.to_string_lossy().to_string(), "A".to_string()), (hidden.to_string_lossy().to_string(), "B".to_string())];
        crate::album::add_items(&lib.conn, id, &items).unwrap();
        crate::hidden::test_marks::hide_folder(&lib.conn, &hidden);
        let album = crate::album::get(&lib.conn, id).unwrap().unwrap();
        let shots = album_shots(&lib.conn, &album, false, false).unwrap();
        assert_eq!(shots.len(), 1);
        assert_eq!((shots[0].stem.as_str(), shots[0].files.len()), ("A", 2));
        assert_eq!(album_shots(&lib.conn, &album, true, false).unwrap().len(), 2);
        crate::hidden::test_marks::hide_album(&lib.conn, id);
        let album = crate::album::get(&lib.conn, id).unwrap().unwrap();
        assert!(album_shots(&lib.conn, &album, false, false).is_err());
        assert_eq!(album_shots(&lib.conn, &album, true, false).unwrap().len(), 2);
    }
}
