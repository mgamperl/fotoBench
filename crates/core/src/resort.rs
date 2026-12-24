//! Bestehende Ordner nach einem Schema (wie beim fotoSync-Import) neu einsortieren.
//!
//! * [`Preset`] – Zielordner, Ordner- und Dateinamen-Muster (Platzhalter wie in [`crate::naming`]),
//!   gespeichert als Vorlage in fotoLib.
//! * [`plan`] – liest den Quellordner, bildet Aufnahmen (gleicher Ordner + Name, z. B. RAF + JPG)
//!   und berechnet Ziele. Belegte Ziele werden zu [`Conflict`]en: bereits vorhandene Dateien am
//!   Ziel oder eine andere Aufnahme dieses Laufs mit demselben Ziel. Ob es sich um ein Duplikat
//!   handelt, entscheidet ein Byte-Vergleich (BLAKE3).
//! * [`execute`] – führt den Plan aus. Nichts wird überschrieben: Ersetzte bzw. verworfene Dateien
//!   kommen in den Papierkorb (Laufwerke ohne Papierkorb: endgültig, das zeigt die Oberfläche
//!   vorher an). Über Laufwerksgrenzen wird kopiert, verglichen und erst dann die Quelle entfernt.
//!   Sidecars (`.xmp`, `.dop`, `.pp3`, Greycard `.gcd`) wandern mit, die Library (Dateien,
//!   Bewertungen, Stichwörter, Alben, Gesichter, Analyse) und der Vorschau-Cache werden nachgeführt.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::NaiveDateTime;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::library::Library;
use crate::meta::{self, Meta};
use crate::naming::{self, Values};
use crate::tr;

/// Vorlage für das Umsortieren.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    /// Zielordner (Wurzel) für Fotos, z. B. `D:\Fotos\Fuji XT5\Catalog`
    pub target: String,
    /// Unterordner-Muster unterhalb des Zielordners, z. B. `{date:yyyy}\{date:mm}\{date:yyyymmdd}[_{event}]`
    pub folder: String,
    /// Eigener Zielordner für Videos (leer = wie Fotos)
    pub video_target: String,
    /// Dateiname ohne Endung, z. B. `{date:yyyymmdd}_{date:hhnnss}_{name}`
    pub file_name: String,
    /// Reguläre Ausdrücke, die aus dem Originalnamen entfernt werden (`{name}`)
    pub remove_patterns: Vec<String>,
    /// Ereignisnamen aus dem bisherigen Ordnernamen übernehmen
    pub keep_event: bool,
    /// Unterordner der Quelle mit einbeziehen
    pub subfolders: bool,
    /// Unterordner der Quelle (z. B. `auswahl\gruppe`) unter dem neuen Zielordner erhalten
    pub keep_subfolders: bool,
    /// Leer gewordene Quellordner entfernen
    pub remove_empty_dirs: bool,
}

impl Default for Preset {
    fn default() -> Self {
        Preset {
            // Name wird gespeichert (Vorlagen) und bleibt deutsch; Anzeige über `i18n::t`
            name: crate::tk!("Wie fotoSync").into(),
            target: r"D:\Fotos\Fuji XT5\Catalog".into(),
            folder: r"{date:yyyy}\{date:mm}\{date:yyyymmdd}[_{event}]".into(),
            video_target: String::new(),
            file_name: "{date:yyyymmdd}_{date:hhnnss}_{name}".into(),
            remove_patterns: crate::naming::default_remove_patterns(),
            keep_event: true,
            subfolders: true,
            keep_subfolders: false,
            remove_empty_dirs: true,
        }
    }
}

/// Teilt eine absolute Ordnervorlage (wie in der fotoSync-Konfiguration) in den festen
/// Anfang und den Teil mit Platzhaltern: `D:\Fotos\{date:yyyy}` → (`D:\Fotos`, `{date:yyyy}`).
pub fn split_template(tpl: &str) -> (String, String) {
    let parts: Vec<&str> = tpl.split(['\\', '/']).collect();
    let i = parts.iter().position(|p| p.contains('{') || p.contains('[')).unwrap_or(parts.len());
    let root = parts[..i].join("\\");
    let root = if root.ends_with(':') { format!("{root}\\") } else { root };
    (root, parts[i..].join("\\"))
}

fn join_tpl(root: &str, rel: &str) -> String {
    let r = root.trim_end_matches(['\\', '/']);
    let rel = rel.trim_start_matches(['\\', '/']);
    if rel.is_empty() { r.to_string() } else { format!("{r}\\{rel}") }
}

impl Preset {
    /// Vorlage aus fotoSync-Einstellungen (absolute Ordnervorlagen).
    pub fn from_fotosync(photo_folder: &str, video_folder: &str, file_name: &str, remove_patterns: &[String]) -> Preset {
        let (target, folder) = split_template(photo_folder);
        let (vt, vf) = split_template(video_folder);
        Preset {
            name: crate::tk!("Wie fotoSync").into(),
            target,
            // Videos nur eigens, wenn ihr Muster gleich aufgebaut ist (sonst wie Fotos)
            video_target: if vf == folder && !vt.eq_ignore_ascii_case(&split_template(photo_folder).0) { vt } else { String::new() },
            folder,
            file_name: file_name.into(),
            remove_patterns: remove_patterns.to_vec(),
            ..Preset::default()
        }
    }

    /// Kommt `{event}` in einem Muster vor?
    pub fn uses_event(&self) -> bool {
        [&self.folder, &self.file_name].iter().any(|t| t.to_lowercase().replace(' ', "").contains("{event"))
    }

    /// Vollständige Ordnervorlage (Ziel + Muster).
    pub fn folder_template(&self, video: bool) -> String {
        let root = if video && !self.video_target.trim().is_empty() { &self.video_target } else { &self.target };
        join_tpl(root.trim(), self.folder.trim())
    }

    /// Prüft die Vorlage; gibt ein Beispiel für ein Foto zurück (Pfad + Dateiname).
    pub fn example(&self) -> Result<String, String> {
        self.example_with_event(tr!("Weihnachtsmarkt"))
    }

    /// Wie [`Preset::example`] mit diesem Ereignis (leer = ohne).
    pub fn example_with_event(&self, event: &str) -> Result<String, String> {
        if self.target.trim().is_empty() {
            return Err(tr!("Zielordner fehlt").into());
        }
        if !Path::new(self.target.trim()).is_absolute() {
            return Err(tr!("Zielordner muss ein vollständiger Pfad sein (z. B. D:\\Fotos)").into());
        }
        let pats = naming::compile_patterns(&self.remove_patterns)?;
        let m = Meta {
            taken: chrono::NaiveDate::from_ymd_opt(2026, 12, 6).and_then(|d| d.and_hms_opt(21, 59, 34)),
            make: "FUJIFILM".into(),
            model: "X-T5".into(),
            ..Default::default()
        };
        let orig = "DSCF0064";
        let name = naming::clean_name(orig, &pats);
        let event = naming::sanitize(event.trim());
        let v = Values { taken: m.taken, name: &name, orig, ext: "RAF", meta: &m, event: &event, card: "" };
        let folder = naming::tidy_path(&naming::render(&self.folder_template(false), &v).map_err(|e| tr!("Ordner-Muster: {e}", e))?);
        let stem = naming::render(&self.file_name, &v).map_err(|e| tr!("Dateiname: {e}", e))?;
        if stem.trim().is_empty() {
            return Err(tr!("Dateiname ist leer").into());
        }
        Ok(format!("{folder}\\{stem}.RAF"))
    }
}

/// Eine Aufnahme der Quelle: Dateien gleichen Namens in einem Ordner (z. B. RAF + JPG).
#[derive(Debug, Clone)]
pub struct SrcGroup {
    pub folder: PathBuf,
    pub stem: String,
    /// Bild-/Videodateien
    pub media: Vec<PathBuf>,
    pub video: bool,
    pub taken: Option<NaiveDateTime>,
}

impl SrcGroup {
    /// Sidecars dieser Aufnahme, die es gerade auf der Platte gibt.
    pub fn sidecars(&self) -> Vec<PathBuf> {
        sidecars_of(&self.folder, &self.stem, &self.media)
    }
}

pub fn sidecars_of(folder: &Path, stem: &str, media: &[PathBuf]) -> Vec<PathBuf> {
    let exts: Vec<String> = media.iter().filter_map(|m| m.extension().map(|e| e.to_string_lossy().to_string())).collect();
    let mut v = crate::xmp::existing_sidecars(folder, stem, &exts);
    for m in media {
        for s in crate::group::sidecars(m, true) {
            if !v.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(s.as_os_str())) {
                v.push(s);
            }
        }
    }
    // weitere Begleitdateien anderer Programme (z. B. ON1 `.on1`): `<stem>.*`, keine Bild-/Videodatei
    let prefix = format!("{}.", stem.to_lowercase());
    if let Ok(rd) = std::fs::read_dir(folder) {
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with(&prefix)
                && e.file_type().is_ok_and(|t| t.is_file())
                && is_media(&p).is_none()
                && !v.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(p.as_os_str()))
            {
                v.push(p);
            }
        }
    }
    v
}

/// Was am Ziel schon da ist.
#[derive(Debug, Clone)]
pub enum Existing {
    /// Dateien auf der Platte (Bild-/Videodateien mit dem Zielnamen)
    Disk(Vec<PathBuf>),
    /// Eine andere Aufnahme dieses Laufs (Index in [`Plan::items`]) hat dasselbe Ziel
    Planned(usize),
    /// Byte-gleiche Aufnahme in einem bevorzugten Ordner (siehe [`mark_preferred_duplicates`]) –
    /// das Einsortieren würde ein neues Duplikat erzeugen
    Preferred { folder: PathBuf, stem: String, files: Vec<PathBuf> },
}

#[derive(Debug, Clone)]
pub struct Conflict {
    pub existing: Existing,
    /// Alle Dateien, die es auf beiden Seiten gibt, sind byte-gleich (Duplikat)
    pub identical: bool,
    /// Endungen, die nur die einsortierte Aufnahme hat (z. B. RAF, wenn am Ziel nur das JPG liegt)
    pub only_incoming: Vec<String>,
    /// Freier Name für „beide behalten“
    pub both_stem: String,
    /// Kennzahlen `[vorhanden, neu]` für „beste Auflösung“ (gefüllt von [`Plan::measure_sides`])
    pub sides: [SideInfo; 2],
}

/// Kennzahlen einer Seite eines Konflikts: größte Pixelzahl ihrer Bilddateien, Dateigröße
/// insgesamt und ob ein RAW dabei ist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SideInfo {
    /// Breite × Höhe der größten Bilddatei (None = nicht lesbar, z. B. Video)
    pub pixels: Option<(u32, u32)>,
    pub bytes: u64,
    pub raw: bool,
}

impl SideInfo {
    /// Liest die Kennzahlen aus den Dateien (nur Dateiköpfe bzw. EXIF).
    pub fn of(files: &[PathBuf]) -> SideInfo {
        let bytes = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        let raw = files.iter().any(|f| f.extension().is_some_and(|e| crate::group::RAW_EXT.iter().any(|r| r.eq_ignore_ascii_case(&e.to_string_lossy()))));
        let pixels = files.iter().filter_map(|f| pixel_size(f)).max_by_key(|(w, h)| *w as u64 * *h as u64);
        SideInfo { pixels, bytes, raw }
    }

    pub fn megapixels(&self) -> Option<f32> {
        self.pixels.map(|(w, h)| (w as u64 * h as u64) as f32 / 1_000_000.0)
    }
}

/// Pixelmaße einer Bilddatei: Dateikopf (JPG, PNG …), sonst EXIF (RAW, HEIF).
fn pixel_size(f: &Path) -> Option<(u32, u32)> {
    let ext = f.extension()?.to_string_lossy().to_lowercase();
    if crate::group::video_extensions().any(|v| v == ext) {
        return None;
    }
    if let Some(d) = crate::similar::dimensions(f).filter(|d| d.0 > 0 && d.1 > 0) {
        return Some(d);
    }
    let exif = crate::meta::open_exif(f)?;
    let dim = |tags: [exif::Tag; 2]| tags.iter().find_map(|t| exif.get_field(*t, exif::In::PRIMARY).and_then(|v| v.value.get_uint(0)));
    let w = dim([exif::Tag::PixelXDimension, exif::Tag::ImageWidth])?;
    let h = dim([exif::Tag::PixelYDimension, exif::Tag::ImageLength])?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Welche Seite ist die bessere Fassung? `Some(true)` = die neue, `Some(false)` = die vorhandene,
/// `None` = gleichwertig. Regel: mehr Pixel; bei gleicher (oder unbekannter) Pixelzahl die Seite
/// mit RAW; dann die größere Datei (weniger stark komprimiert).
pub fn better_incoming(existing: &SideInfo, incoming: &SideInfo) -> Option<bool> {
    let px = |s: &SideInfo| s.pixels.map(|(w, h)| w as u64 * h as u64).unwrap_or(0);
    let order = px(incoming).cmp(&px(existing)).then(incoming.raw.cmp(&existing.raw)).then(incoming.bytes.cmp(&existing.bytes));
    match order {
        std::cmp::Ordering::Greater => Some(true),
        std::cmp::Ordering::Less => Some(false),
        std::cmp::Ordering::Equal => None,
    }
}

/// Behandlung einer Aufnahme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Verschieben (kein Konflikt)
    Move,
    /// Beide behalten: unter freiem Namen (`…_1`) einsortieren
    KeepBoth,
    /// Vorhandene behalten, diese verwerfen (Papierkorb). Bei Duplikaten wandern fehlende
    /// Dateien (z. B. das RAF) und ein fehlendes Sidecar zur vorhandenen Aufnahme.
    KeepExisting,
    /// Diese behalten und die vorhandene ersetzen (vorhandene in den Papierkorb)
    KeepIncoming,
    /// Nicht anfassen
    Skip,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub src: SrcGroup,
    pub dest_folder: PathBuf,
    pub dest_stem: String,
    pub event: String,
    pub conflict: Option<Conflict>,
    pub action: Action,
}

impl Item {
    /// Zielpfad einer Datei der Aufnahme bei Namen `stem`.
    pub fn dest_for(&self, media: &Path, stem: &str) -> PathBuf {
        let ext = media.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        self.dest_folder.join(format!("{stem}.{ext}"))
    }
}

impl Plan {
    /// Name, unter dem Aufnahme `i` nach dem Lauf am Ziel liegt (None = bleibt bzw. wird verworfen).
    pub fn final_stem(&self, i: usize) -> Option<String> {
        self.final_stem_depth(i, 0)
    }

    fn final_stem_depth(&self, i: usize, depth: usize) -> Option<String> {
        let it = self.items.get(i)?;
        if depth > 8 {
            return None;
        }
        match (it.action, &it.conflict) {
            (Action::Move | Action::KeepIncoming, _) => Some(it.dest_stem.clone()),
            (Action::KeepBoth, Some(c)) => Some(c.both_stem.clone()),
            (Action::KeepBoth, None) => Some(it.dest_stem.clone()),
            (Action::KeepExisting, Some(Conflict { existing: Existing::Planned(j), .. })) => self.final_stem_depth(*j, depth + 1),
            // bleibt im bevorzugten Ordner, belegt das Ziel nicht
            (Action::KeepExisting, Some(Conflict { existing: Existing::Preferred { .. }, .. })) => None,
            (Action::KeepExisting, _) => Some(it.dest_stem.clone()),
            (Action::Skip, _) => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Plan {
    pub root: PathBuf,
    /// Aufnahmen insgesamt
    pub total: usize,
    /// schon richtig einsortiert
    pub correct: usize,
    /// zu verschieben bzw. mit Konflikt
    pub items: Vec<Item>,
    pub errors: Vec<String>,
}

impl Plan {
    pub fn conflicts(&self) -> usize {
        self.items.iter().filter(|i| i.conflict.is_some()).count()
    }
    pub fn duplicates(&self) -> usize {
        self.items.iter().filter(|i| i.conflict.as_ref().is_some_and(|c| c.identical)).count()
    }
    /// Bild-/Videodateien, die bei der aktuellen Auswahl in den Papierkorb kommen.
    pub fn to_trash(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for it in &self.items {
            match (it.action, &it.conflict) {
                (Action::KeepExisting, Some(c)) => {
                    let stays = matches!(c.existing, Existing::Planned(j) if self.final_stem(j).is_none());
                    if !(stays && c.identical && !c.only_incoming.is_empty()) {
                        v.extend(it.src.media.iter().filter(|m| !(c.identical && c.only_incoming.iter().any(|e| ext_is(m, e)))).cloned())
                    }
                }
                (Action::KeepIncoming, Some(c)) => match &c.existing {
                    Existing::Disk(files) => v.extend(files.iter().filter(|f| !kept_on_replace(c, &it.src.media, f)).cloned()),
                    Existing::Planned(j) => v.extend(self.items[*j].src.media.iter().cloned()),
                    Existing::Preferred { .. } => {}
                },
                _ => {}
            }
        }
        v
    }

    /// Dateien der vorhandenen Seite von Konflikt `i` (leer ohne Konflikt).
    pub fn existing_files(&self, i: usize) -> Vec<PathBuf> {
        match self.items.get(i).and_then(|it| it.conflict.as_ref()).map(|c| &c.existing) {
            Some(Existing::Disk(f)) => f.clone(),
            Some(Existing::Planned(j)) => self.items.get(*j).map(|o| o.src.media.clone()).unwrap_or_default(),
            Some(Existing::Preferred { files, .. }) => files.clone(),
            None => Vec::new(),
        }
    }

    /// Kennzahlen beider Seiten aller Konflikte lesen (Hintergrund, nach dem Planen).
    pub fn measure_sides(&mut self) {
        for i in 0..self.items.len() {
            if self.items[i].conflict.is_none() {
                continue;
            }
            let sides = [SideInfo::of(&self.existing_files(i)), SideInfo::of(&self.items[i].src.media)];
            if let Some(c) = self.items[i].conflict.as_mut() {
                c.sides = sides;
            }
        }
    }

    /// Darf Konflikt `i` auf „neue behalten“ stehen, ohne dass Einmaliges verloren geht?
    /// Nicht bei Duplikaten aus bevorzugten Ordnern (dort bleibt die vorhandene immer) und nicht,
    /// wenn eine ebenfalls einsortierte, byte-gleiche Aufnahme Formate hat, die der neuen fehlen
    /// (sie würde ganz verworfen). Am Ziel liegende Formate, die der neuen fehlen, bleiben bei
    /// einem Duplikat liegen (siehe [`execute`]).
    pub fn keep_incoming_ok(&self, i: usize) -> bool {
        let Some(it) = self.items.get(i) else { return false };
        match it.conflict.as_ref().map(|c| (&c.existing, c.identical)) {
            Some((Existing::Disk(_), _)) => true,
            Some((Existing::Planned(j), identical)) => {
                !identical || self.items.get(*j).is_some_and(|o| o.src.media.iter().all(|m| it.src.media.iter().any(|n| same_ext(m, n))))
            }
            _ => false,
        }
    }

    /// Darf Konflikt `i` auf `a` stehen? Nur Konflikte; „neue behalten“ nur nach
    /// [`Plan::keep_incoming_ok`], „verschieben“ gibt es für Konflikte nicht.
    pub fn action_allowed(&self, i: usize, a: Action) -> bool {
        let Some(it) = self.items.get(i) else { return false };
        match a {
            _ if it.conflict.is_none() => false,
            Action::Move => false,
            Action::KeepIncoming => self.keep_incoming_ok(i),
            Action::KeepExisting | Action::KeepBoth | Action::Skip => true,
        }
    }

    /// Setzt Konflikt `i` auf `a`, wenn erlaubt ([`Plan::action_allowed`]). `true` = geändert.
    pub fn set_action(&mut self, i: usize, a: Action) -> bool {
        if !self.action_allowed(i, a) || self.items[i].action == a {
            return false;
        }
        self.items[i].action = a;
        true
    }

    /// Ursprünglicher Vorschlag für Konflikt `i`: Duplikate vorhandene behalten, sonst beide.
    pub fn proposed_action(&self, i: usize) -> Option<Action> {
        let c = self.items.get(i)?.conflict.as_ref()?;
        Some(if c.identical { Action::KeepExisting } else { Action::KeepBoth })
    }

    /// Entscheidung „beste Auflösung“ für Konflikt `i`: Byte-gleiche Duplikate bleiben bei der
    /// vorhandenen (fehlende Formate wandern dorthin); sonst gewinnt die bessere Fassung nach
    /// [`better_incoming`], bei Gleichstand die vorhandene. None ohne Konflikt.
    pub fn best_action(&self, i: usize) -> Option<Action> {
        let c = self.items.get(i)?.conflict.as_ref()?;
        if c.identical {
            return Some(Action::KeepExisting);
        }
        Some(match better_incoming(&c.sides[0], &c.sides[1]) {
            Some(true) if self.keep_incoming_ok(i) => Action::KeepIncoming,
            _ => Action::KeepExisting,
        })
    }
}

/// Bleibt die vorhandene Datei `f` liegen, wenn die neue Aufnahme sie ersetzt? Bei Duplikaten
/// ja, wenn die neue Aufnahme dieses Format nicht hat (sonst ginge es verloren).
fn kept_on_replace(c: &Conflict, incoming: &[PathBuf], f: &Path) -> bool {
    c.identical && !incoming.iter().any(|m| same_ext(m, f))
}

fn same_ext(a: &Path, b: &Path) -> bool {
    let e = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_lowercase());
    e(a) == e(b)
}

fn ext_is(p: &Path, ext: &str) -> bool {
    p.extension().is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext))
}

fn key_of(folder: &Path, stem: &str) -> String {
    format!("{}\\{}", folder.to_string_lossy().trim_end_matches('\\'), stem).to_lowercase()
}

fn is_media(p: &Path) -> Option<bool> {
    let ext = p.extension()?.to_string_lossy().to_lowercase();
    if crate::group::video_extensions().any(|e| e == ext) {
        Some(true)
    } else if crate::group::all_extensions().any(|e| e == ext) {
        Some(false)
    } else {
        None
    }
}

/// Bild-/Videodateien eines Ordners (ohne versteckte Ordner wie `.greycard`).
fn list_media(root: &Path, recursive: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if recursive {
                    stack.push(p);
                }
            } else if ft.is_file() && is_media(&p).is_some() {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Fasst Dateien gleichen Namens zu Aufnahmen zusammen. Als Video gilt eine Aufnahme nur, wenn
/// sie ausschließlich aus Videos besteht: Bei Foto + Video gleichen Namens (z. B. Bewegungsfotos
/// vom Handy) kommen Aufnahmezeit und Zielordner vom Foto – sonst würde das Foto als Video
/// gelesen, und es bliebe nur das Dateidatum.
fn group_media(files: Vec<PathBuf>) -> Vec<SrcGroup> {
    let mut map: HashMap<String, SrcGroup> = HashMap::new();
    let mut order = Vec::new();
    for f in files {
        let folder = f.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let k = key_of(&folder, &stem);
        let video = is_media(&f) == Some(true);
        let g = map.entry(k.clone()).or_insert_with(|| {
            order.push(k);
            SrcGroup { folder, stem, media: Vec::new(), video: true, taken: None }
        });
        g.video &= video;
        g.media.push(f);
    }
    order.into_iter().filter_map(|k| map.remove(&k)).collect()
}

/// Ereignisnamen aus dem bisherigen Ordner zurückgewinnen – auch aus übergeordneten Ordnern
/// (z. B. `20250614_Ausflug\auswahl`).
fn guess_event(folder_tpl: &str, v: &Values, current_dir: &Path) -> String {
    current_dir.ancestors().take(4).map(|d| guess_event_at(folder_tpl, v, d)).find(|e| !e.is_empty()).unwrap_or_default()
}

/// Wie in `fotosync::reorg`: Ereignisnamen aus genau diesem Ordner zurückgewinnen.
fn guess_event_at(folder_tpl: &str, v: &Values, current_dir: &Path) -> String {
    const MARK: &str = "FOTOSYNCEVENTMARK";
    let marked = Values { event: MARK, ..*v };
    let Ok(rendered) = naming::render(folder_tpl, &marked) else { return String::new() };
    let rendered = naming::tidy_path(&rendered);
    let tpl_parts: Vec<&str> = rendered.split('\\').collect();
    let Some(idx) = tpl_parts.iter().position(|p| p.contains(MARK)) else { return String::new() };
    let from_end = tpl_parts.len() - 1 - idx;
    let cur: Vec<String> = current_dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if from_end >= cur.len() {
        return String::new();
    }
    let c = &cur[cur.len() - 1 - from_end];
    let (prefix, suffix) = tpl_parts[idx].split_once(MARK).unwrap();
    let lc = c.to_lowercase();
    if c.len() > prefix.len() + suffix.len() && lc.starts_with(&prefix.to_lowercase()) && lc.ends_with(&suffix.to_lowercase()) {
        c[prefix.len()..c.len() - suffix.len()].trim().to_string()
    } else {
        String::new()
    }
}

/// Bevorzugte Datei für das Aufnahmedatum (JPEG/HEIF lesen sich schneller als RAW).
fn primary(media: &[PathBuf]) -> &Path {
    media
        .iter()
        .find(|m| m.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "jpg" | "jpeg" | "hif" | "heif" | "heic")))
        .unwrap_or(&media[0])
}

/// Sind zwei Dateien byte-gleich?
pub fn identical(a: &Path, b: &Path) -> Result<bool> {
    if std::fs::metadata(a)?.len() != std::fs::metadata(b)?.len() {
        return Ok(false);
    }
    Ok(hash_file(a)? == hash_file(b)?)
}

pub fn hash_file(p: &Path) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    let mut f = std::fs::File::open(p).with_context(|| p.display().to_string())?;
    std::io::copy(&mut f, &mut h)?;
    Ok(h.finalize())
}

/// Dateien eines Ordners nach (kleingeschriebenem) Namen ohne Endung – nur Bild/Video.
type DirIndex = HashMap<String, Vec<PathBuf>>;

fn dir_index<'a>(cache: &'a mut HashMap<PathBuf, DirIndex>, dir: &Path) -> &'a DirIndex {
    cache.entry(dir.to_path_buf()).or_insert_with(|| {
        let mut m: DirIndex = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if e.file_type().is_ok_and(|t| t.is_file()) && is_media(&p).is_some() {
                    let s = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
                    m.entry(s).or_default().push(p);
                }
            }
        }
        m
    })
}

/// Vergleicht die einsortierte Aufnahme mit vorhandenen Dateien (gleiche Endung).
/// Gibt (alle gemeinsamen byte-gleich und mindestens eine gemeinsam, nur einsortiert vorhandene Endungen) zurück.
fn compare(incoming: &[PathBuf], existing: &[PathBuf]) -> (bool, Vec<String>) {
    let mut common = 0;
    let mut same = true;
    let mut only = Vec::new();
    for m in incoming {
        let ext = m.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        match existing.iter().find(|e| ext_is(e, &ext)) {
            Some(e) => {
                common += 1;
                if same && !identical(m, e).unwrap_or(false) {
                    same = false;
                }
            }
            None => only.push(ext),
        }
    }
    (common > 0 && same, only)
}

/// Plant das Umsortieren von `root`. `progress(erledigt, gesamt)` je Aufnahme.
pub fn plan(root: &Path, preset: &Preset, progress: impl FnMut(usize, usize)) -> Result<Plan> {
    plan_with_event(root, preset, "", progress)
}

/// Wie [`plan`], mit einem Ereignisnamen für alle Aufnahmen (`{event}`). Leer = je Aufnahme aus
/// dem bisherigen Ordnernamen (wenn [`Preset::keep_event`]) bzw. ohne Ereignis.
pub fn plan_with_event(root: &Path, preset: &Preset, event: &str, mut progress: impl FnMut(usize, usize)) -> Result<Plan> {
    let fixed_event = naming::sanitize(event.trim());
    if !root.is_dir() {
        bail!("Ordner {} existiert nicht", root.display());
    }
    if let Err(e) = preset.example() {
        bail!("{e}");
    }
    let patterns = naming::compile_patterns(&preset.remove_patterns).map_err(|e| anyhow::anyhow!(e))?;
    let groups = group_media(list_media(root, preset.subfolders));
    let mut p = Plan { root: root.to_path_buf(), total: groups.len(), ..Default::default() };

    // 1. Ziel jeder Aufnahme berechnen
    struct Target {
        g: SrcGroup,
        folder: PathBuf,
        stem: String,
        event: String,
    }
    let mut targets: Vec<Target> = Vec::new();
    let n = groups.len();
    for (i, mut g) in groups.into_iter().enumerate() {
        progress(i, n);
        let mut m = meta::read(primary(&g.media), g.video);
        // In der Sidecar korrigierte Aufnahmezeit (falsches Kamerajahr) gilt vor dem EXIF
        let exts: Vec<String> = g.media.iter().filter_map(|p| p.extension().map(|e| e.to_string_lossy().to_string())).collect();
        if let Some(t) = crate::rating::sidecar_taken(&g.folder, &g.stem, &exts).and_then(|t| NaiveDateTime::parse_from_str(&t, "%Y-%m-%dT%H:%M:%S").ok()) {
            m.taken = Some(t);
        }
        g.taken = m.taken;
        let ext = primary(&g.media).extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = naming::clean_name(&g.stem, &patterns);
        let tpl = preset.folder_template(g.video);
        let base = Values { taken: m.taken, name: &name, orig: &g.stem, ext: &ext, meta: &m, event: "", card: "" };
        let event = if !fixed_event.is_empty() {
            fixed_event.clone()
        } else if preset.keep_event {
            guess_event(&tpl, &base, &g.folder)
        } else {
            String::new()
        };
        let v = Values { event: &event, ..base };
        let rendered = (|| -> Result<(PathBuf, String), String> {
            let mut folder = PathBuf::from(naming::tidy_path(&naming::render(&tpl, &v)?));
            // Unterordner der Quelle unter dem neuen Ordner beibehalten
            if preset.keep_subfolders
                && let Ok(rel) = g.folder.strip_prefix(root)
                && !rel.as_os_str().is_empty()
            {
                folder = folder.join(rel);
            }
            let mut stem = naming::render(&preset.file_name, &v)?;
            if stem.trim().is_empty() {
                stem = g.stem.clone();
            }
            Ok((folder, stem))
        })();
        match rendered {
            Ok((folder, stem)) => targets.push(Target { g, folder, stem, event }),
            Err(e) => p.errors.push(format!("{}: {e}", g.folder.join(&g.stem).display())),
        }
    }

    // 2. Schon richtig einsortierte zuerst belegen
    let mut taken_keys: HashSet<String> = HashSet::new();
    let mut movers = Vec::new();
    for t in targets {
        let src_key = key_of(&t.g.folder, &t.g.stem);
        if key_of(&t.folder, &t.stem) == src_key {
            p.correct += 1;
            taken_keys.insert(src_key);
        } else {
            movers.push(t);
        }
    }
    // Quell-Aufnahmen, die verschoben werden, gelten am alten Platz nicht mehr als „vorhanden“
    let leaving: HashSet<String> = movers.iter().map(|t| key_of(&t.g.folder, &t.g.stem)).collect();

    // 3. Ziele der übrigen prüfen. Je Ziel: Aufnahmen dieses Laufs, die dorthin wollen
    let mut planned: HashMap<String, Vec<usize>> = HashMap::new();
    let mut dirs: HashMap<PathBuf, DirIndex> = HashMap::new();
    for t in movers {
        let k = key_of(&t.folder, &t.stem);
        let on_disk: Vec<PathBuf> = if leaving.contains(&k) { Vec::new() } else { dir_index(&mut dirs, &t.folder).get(&t.stem.to_lowercase()).cloned().unwrap_or_default() };
        // Kandidaten: am Ziel vorhandene Dateien und andere Aufnahmen dieses Laufs; ein
        // byte-gleicher Kandidat geht vor (dann ist es ein Duplikat)
        let mut cands: Vec<(Existing, bool, Vec<String>)> = Vec::new();
        if !on_disk.is_empty() {
            let (same, only) = compare(&t.g.media, &on_disk);
            cands.push((Existing::Disk(on_disk), same, only));
        }
        for &j in planned.get(&k).map(Vec::as_slice).unwrap_or(&[]) {
            let (same, only) = compare(&t.g.media, &p.items[j].src.media);
            cands.push((Existing::Planned(j), same, only));
        }
        let conflict = match cands.iter().position(|c| c.1) {
            Some(i) => Some(cands.swap_remove(i)),
            None if !cands.is_empty() => Some(cands.swap_remove(0)),
            None => None,
        };
        let idx = p.items.len();
        planned.entry(k.clone()).or_default().push(idx);
        let item = match conflict {
            None => {
                taken_keys.insert(k);
                Item { src: t.g, dest_folder: t.folder, dest_stem: t.stem, event: t.event, conflict: None, action: Action::Move }
            }
            Some((existing, identical, only_incoming)) => {
                // freien Namen für „beide behalten“ suchen
                let mut both = String::new();
                for n in 1.. {
                    let s = format!("{}_{n}", t.stem);
                    let kk = key_of(&t.folder, &s);
                    if !taken_keys.contains(&kk) && !dir_index(&mut dirs, &t.folder).contains_key(&s.to_lowercase()) {
                        taken_keys.insert(kk);
                        both = s;
                        break;
                    }
                }
                let action = if identical { Action::KeepExisting } else { Action::KeepBoth };
                Item {
                    src: t.g,
                    dest_folder: t.folder,
                    dest_stem: t.stem,
                    event: t.event,
                    conflict: Some(Conflict { existing, identical, only_incoming, both_stem: both, sides: Default::default() }),
                    action,
                }
            }
        };
        p.items.push(item);
    }
    progress(n, n);
    Ok(p)
}

/// Sucht für die zu verschiebenden Aufnahmen byte-gleiche Aufnahmen in bevorzugten Ordnern
/// (Library-Index) und trägt sie als Konflikt ein: Vorschlag „vorhandene behalten“, fehlende
/// Formate wandern dorthin. Aufnahmen, die selbst in einem bevorzugten Ordner liegen, und
/// solche mit schon erkanntem Duplikat am Ziel bleiben unberührt. Gibt die Anzahl zurück.
pub fn mark_preferred_duplicates(plan: &mut Plan, lib: &Library, prefs: &[PathBuf]) -> Result<usize> {
    if prefs.is_empty() || plan.items.is_empty() {
        return Ok(0);
    }
    let in_pref = |folder: &Path| prefs.iter().any(|p| crate::library::path_under(folder, p));
    // Dateien der bevorzugten Ordner: Größe → (Pfad, Ordner, Stamm)
    let mut by_size: HashMap<u64, Vec<(PathBuf, PathBuf, String)>> = HashMap::new();
    let mut by_shot: HashMap<String, Vec<PathBuf>> = HashMap::new();
    {
        let mut st = lib.conn.prepare("SELECT path, folder, stem, size FROM files WHERE kind != 'other' AND size > 0")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))?;
        for row in rows {
            let (path, folder, stem, size) = row?;
            let folder = PathBuf::from(folder);
            if !in_pref(&folder) {
                continue;
            }
            let path = PathBuf::from(path);
            by_shot.entry(key_of(&folder, &stem)).or_default().push(path.clone());
            by_size.entry(size as u64).or_default().push((path, folder, stem));
        }
    }
    if by_size.is_empty() {
        return Ok(0);
    }
    // Aufnahmen, die dieser Lauf wegbewegt, zählen nicht als vorhanden
    let leaving: HashSet<String> = plan.items.iter().map(|i| key_of(&i.src.folder, &i.src.stem)).collect();
    let mut hashes: HashMap<PathBuf, Option<blake3::Hash>> = HashMap::new();
    let mut hash = |p: &Path| *hashes.entry(p.to_path_buf()).or_insert_with(|| hash_file(p).ok());
    let mut n = 0;
    for it in plan.items.iter_mut() {
        if in_pref(&it.src.folder) || it.conflict.as_ref().is_some_and(|c| c.identical) {
            continue;
        }
        let mut found: Option<(PathBuf, String)> = None;
        'files: for m in &it.src.media {
            let Ok(size) = std::fs::metadata(m).map(|md| md.len()) else { continue };
            for (cand, folder, stem) in by_size.get(&size).map(Vec::as_slice).unwrap_or(&[]) {
                if leaving.contains(&key_of(folder, stem)) || !cand.is_file() {
                    continue;
                }
                if hash(m).is_some() && hash(m) == hash(cand) {
                    found = Some((folder.clone(), stem.clone()));
                    break 'files;
                }
            }
        }
        let Some((folder, stem)) = found else { continue };
        let files: Vec<PathBuf> = by_shot.get(&key_of(&folder, &stem)).cloned().unwrap_or_default().into_iter().filter(|p| p.is_file()).collect();
        let (same, only) = compare(&it.src.media, &files);
        if !same {
            continue;
        }
        it.conflict = Some(Conflict {
            existing: Existing::Preferred { folder, stem, files },
            identical: true,
            only_incoming: only,
            both_stem: it.dest_stem.clone(),
            sides: Default::default(),
        });
        it.action = Action::KeepExisting;
        n += 1;
    }
    Ok(n)
}

/// Ergebnis eines Laufs.
#[derive(Debug, Default, Clone)]
pub struct Report {
    /// verschobene Aufnahmen
    pub moved: usize,
    /// davon unter neuem Namen (beide behalten)
    pub renamed_both: usize,
    /// verworfene Aufnahmen (Duplikate bzw. ersetzte)
    pub dropped: usize,
    pub skipped: usize,
    /// Dateien im Papierkorb / endgültig gelöscht
    pub trashed: usize,
    pub deleted: usize,
    pub sidecars: usize,
    pub removed_dirs: usize,
    pub errors: Vec<String>,
    /// Ordner, in die einsortiert wurde (zum Einlesen in die Library)
    pub dest_folders: Vec<PathBuf>,
    /// Von [`move_shots`] verschobene Aufnahmen: (alter Ordner, Stamm, Dateinamen der
    /// Bild-/Videodateien) – zum Zurückverschieben (Aktivitäten)
    pub moved_shots: Vec<(PathBuf, String, Vec<String>)>,
    pub log_file: Option<PathBuf>,
}

fn same_volume(a: &Path, b: &Path) -> bool {
    match (a.components().next(), b.components().next()) {
        (Some(Component::Prefix(x)), Some(Component::Prefix(y))) => x.as_os_str().to_string_lossy().eq_ignore_ascii_case(&y.as_os_str().to_string_lossy()),
        (Some(Component::RootDir), Some(Component::RootDir)) => true,
        _ => false,
    }
}

/// Umbenennen ohne Überschreiben.
#[cfg(windows)]
fn rename_no_replace(from: &Path, to: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    let a: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) }.with_context(|| format!("{} → {}", from.display(), to.display()))
}

#[cfg(not(windows))]
fn rename_no_replace(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        bail!("{} existiert bereits", to.display());
    }
    std::fs::rename(from, to).with_context(|| format!("{} → {}", from.display(), to.display()))
}

/// Verschiebt eine Datei sicher (nie überschreiben). Über Laufwerksgrenzen: kopieren,
/// vergleichen, dann Quelle löschen.
pub fn move_file_safe(src: &Path, dest: &Path) -> Result<()> {
    if dest.exists() {
        bail!("Ziel existiert bereits: {}", dest.display());
    }
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).with_context(|| d.display().to_string())?;
    }
    if same_volume(src, dest) {
        return rename_no_replace(src, dest);
    }
    let tmp = dest.with_file_name(format!("{}.fotolib-part", dest.file_name().unwrap().to_string_lossy()));
    std::fs::copy(src, &tmp).with_context(|| format!("{} → {}", src.display(), tmp.display()))?;
    if let Ok(m) = std::fs::metadata(src).and_then(|m| m.modified()) {
        let _ = std::fs::File::options().write(true).open(&tmp).and_then(|f| f.set_modified(m));
    }
    if hash_file(src)? != hash_file(&tmp)? {
        let _ = std::fs::remove_file(&tmp);
        bail!("Kopie von {} weicht ab – Quelle bleibt", src.display());
    }
    rename_no_replace(&tmp, dest)?;
    std::fs::remove_file(src).with_context(|| format!("Quelle nach dem Kopieren löschen: {}", src.display()))
}

/// Zielname eines Sidecars: `<stem><rest>` → `<new_stem><rest>`, Unterordner (z. B. `.greycard`) bleibt.
fn sidecar_dest(sc: &Path, src_folder: &Path, src_stem: &str, dest_folder: &Path, dest_stem: &str) -> PathBuf {
    let rel = sc.strip_prefix(src_folder).map(Path::to_path_buf).unwrap_or_else(|_| PathBuf::from(sc.file_name().unwrap()));
    let name = rel.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let new_name = if name.len() >= src_stem.len() && name[..src_stem.len()].eq_ignore_ascii_case(src_stem) {
        format!("{dest_stem}{}", &name[src_stem.len()..])
    } else {
        name
    };
    dest_folder.join(rel.parent().unwrap_or(Path::new(""))).join(new_name)
}

/// Entfernt Dateien: Papierkorb, wo es einen gibt, sonst endgültig.
fn remove(files: &[PathBuf], rep: &mut Report) {
    let present: Vec<&PathBuf> = files.iter().filter(|p| p.exists()).collect();
    let (trash, perm): (Vec<&PathBuf>, Vec<&PathBuf>) = present.into_iter().partition(|p| crate::os::has_trash(p));
    if !trash.is_empty() {
        let res = crate::os::trash(&trash, true);
        for p in trash {
            if p.exists() {
                let why = res.as_ref().err().map(|e| format!(" ({e:#})")).unwrap_or_default();
                rep.errors.push(tr!("{path}: nicht in den Papierkorb verschoben{why}", path = p.display(), why));
            } else {
                rep.trashed += 1;
            }
        }
    }
    for p in perm {
        match std::fs::remove_file(p) {
            Ok(()) => rep.deleted += 1,
            Err(e) => rep.errors.push(format!("{}: {e}", p.display())),
        }
    }
}

/// Library: ganze Aufnahme umziehen (Dateien, Bewertung, Stichwörter, Alben, Gesichter, Analyse).
pub fn library_move_group(lib: &Library, moves: &[(PathBuf, PathBuf)], old_folder: &Path, old_stem: &str, new_folder: &Path, new_stem: &str) -> Result<()> {
    let of = old_folder.to_string_lossy().to_string();
    let nf = new_folder.to_string_lossy().to_string();
    let tx = lib.conn.unchecked_transaction()?;
    for (a, b) in moves {
        let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
        let ext = Path::new(b.as_ref()).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        tx.execute("UPDATE OR REPLACE files SET path = ?2, folder = ?3, stem = ?4, ext = ?5 WHERE path = ?1", params![a, b, nf, new_stem, ext])?;
        for t in ["analysis", "face_scans"] {
            tx.execute(&format!("UPDATE OR REPLACE {t} SET path = ?2 WHERE path = ?1"), params![a, b])?;
        }
        tx.execute("UPDATE faces SET path = ?2, folder = ?3, stem = ?4 WHERE path = ?1", params![a, b, nf, new_stem])?;
        tx.execute("UPDATE quality SET path = ?2 WHERE path = ?1", params![a, b])?;
    }
    if !(of.eq_ignore_ascii_case(&nf) && old_stem.eq_ignore_ascii_case(new_stem)) {
        for t in ["labels", "keywords", "album_items", "quality", "look_keywords"] {
            tx.execute(&format!("UPDATE OR REPLACE {t} SET folder = ?3, stem = ?4 WHERE folder = ?1 AND stem = ?2"), params![of, old_stem, nf, new_stem])?;
        }
        tx.execute("UPDATE faces SET folder = ?3, stem = ?4 WHERE folder = ?1 AND stem = ?2", params![of, old_stem, nf, new_stem])?;
    }
    tx.commit()?;
    Ok(())
}

/// Library: Einträge entfernter Dateien bzw. einer ganz entfernten Aufnahme löschen.
pub fn library_forget(lib: &Library, files: &[PathBuf], whole: Option<(&Path, &str)>) -> Result<()> {
    let tx = lib.conn.unchecked_transaction()?;
    for p in files {
        let p = p.to_string_lossy();
        tx.execute("UPDATE persons SET cover_face = NULL WHERE cover_face IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
        tx.execute("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE path = ?1)", [&p])?;
        for t in ["faces", "face_scans", "analysis", "files"] {
            tx.execute(&format!("DELETE FROM {t} WHERE path = ?1"), [&p])?;
        }
    }
    if let Some((folder, stem)) = whole {
        let f = folder.to_string_lossy();
        tx.execute("UPDATE persons SET cover_face = NULL WHERE cover_face IN (SELECT id FROM faces WHERE folder = ?1 AND stem = ?2)", params![f, stem])?;
        tx.execute("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE folder = ?1 AND stem = ?2)", params![f, stem])?;
        for t in ["faces", "labels", "keywords", "album_items", "quality", "look_keywords", "files"] {
            tx.execute(&format!("DELETE FROM {t} WHERE folder = ?1 AND stem = ?2"), params![f, stem])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Verschiebt Medien + Sidecars einer Aufnahme unter `dest_stem` nach `dest_folder`.
/// `only`: nur diese Bilddateien (None = alle). Gibt die verschobenen Paare zurück.
fn move_group(g: &SrcGroup, only: Option<&[PathBuf]>, dest_folder: &Path, dest_stem: &str, with_sidecars: bool, rep: &mut Report, log: &mut Vec<String>) -> Vec<(PathBuf, PathBuf)> {
    let sidecars = if with_sidecars { g.sidecars() } else { Vec::new() };
    let mut moved = Vec::new();
    let mut failed = false;
    for m in g.media.iter().filter(|m| only.is_none_or(|o| o.contains(m))) {
        let ext = m.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let d = dest_folder.join(format!("{dest_stem}.{ext}"));
        match move_file_safe(m, &d) {
            Ok(()) => {
                log.push(format!("{};{}", m.display(), d.display()));
                crate::preview::move_cached(m, &d);
                moved.push((m.clone(), d));
            }
            Err(e) => {
                failed = true;
                rep.errors.push(format!("{e:#}"));
            }
        }
    }
    // Sidecars nur, wenn alle Bilder umgezogen sind (sonst gehören sie weiter zu den übrigen)
    if !failed {
        for sc in sidecars {
            let d = sidecar_dest(&sc, &g.folder, &g.stem, dest_folder, dest_stem);
            if d.exists() {
                rep.errors.push(tr!("Sidecar nicht verschoben, Ziel existiert: {path}", path = d.display()));
                continue;
            }
            match move_file_safe(&sc, &d) {
                Ok(()) => {
                    rep.sidecars += 1;
                    log.push(format!("{};{}", sc.display(), d.display()));
                }
                Err(e) => rep.errors.push(format!("{e:#}")),
            }
        }
    }
    moved
}

/// Aufnahmen unter ihrem Namen in einen anderen Ordner verschieben (Ziehen in fotoLib).
/// Bild-/Videodateien, Sidecars, Vorschau-Cache und Library ziehen mit. Gibt es im Ziel schon
/// eine Aufnahme gleichen Namens, bleibt die Aufnahme liegen (Fehlermeldung, nichts wird
/// überschrieben). `progress(erledigt, gesamt, aktuelle Datei)`.
pub fn move_shots(shots: &[SrcGroup], dest: &Path, lib: Option<&Library>, mut progress: impl FnMut(usize, usize, &Path)) -> Report {
    let mut rep = Report::default();
    let mut log = Vec::new();
    let mut dirs: HashMap<PathBuf, DirIndex> = HashMap::new();
    for (i, g) in shots.iter().enumerate() {
        progress(i, shots.len(), g.media.first().map(PathBuf::as_path).unwrap_or(Path::new("")));
        if crate::library::path_under(&g.folder, dest) && crate::library::path_under(dest, &g.folder) {
            rep.skipped += 1;
            continue;
        }
        if dir_index(&mut dirs, dest).contains_key(&g.stem.to_lowercase()) {
            rep.errors.push(tr!("{shot}: im Zielordner gibt es schon eine Aufnahme mit diesem Namen – nicht verschoben", shot = g.folder.join(&g.stem).display()));
            rep.skipped += 1;
            continue;
        }
        let moved = move_group(g, None, dest, &g.stem, true, &mut rep, &mut log);
        if moved.is_empty() {
            continue;
        }
        rep.moved += 1;
        rep.moved_shots.push((g.folder.clone(), g.stem.clone(), g.media.iter().filter_map(|m| m.file_name()).map(|n| n.to_string_lossy().to_string()).collect()));
        if let Some(idx) = dirs.get_mut(dest) {
            idx.insert(g.stem.to_lowercase(), moved.iter().map(|m| m.1.clone()).collect());
        }
        if let Some(lib) = lib
            && let Err(e) = library_move_group(lib, &moved, &g.folder, &g.stem, dest, &g.stem)
        {
            rep.errors.push(format!("Library: {e:#}"));
        }
    }
    progress(shots.len(), shots.len(), Path::new(""));
    if rep.moved > 0 {
        rep.dest_folders.push(dest.to_path_buf());
    }
    // Ereignis des Zielordners als Stichwort
    if let Some(lib) = lib {
        crate::event_keywords::apply_folders_if_enabled(lib, &rep.dest_folders);
    }
    rep
}

/// Führt den Plan aus. `progress(erledigt, gesamt, aktuelle Datei)`.
/// Bewertung einer ersetzten Aufnahme mit der der neuen zusammenführen (höhere Sterne, Pick
/// vor Reject vor nichts – wie beim Löschen von Duplikaten), damit nichts verloren geht.
fn carry_labels(old: &crate::xmp::Labels, folder: &Path, stem: &str, moved: &[(PathBuf, PathBuf)], lib: Option<&Library>, rep: &mut Report) {
    use crate::xmp::Pick;
    let media: Vec<PathBuf> = moved.iter().map(|(_, d)| d.clone()).collect();
    let exts = crate::rating::extensions(&media);
    let cur = crate::rating::read(folder, stem, &exts).unwrap_or_default();
    let rank = |p: Pick| match p {
        Pick::Accepted => 3,
        Pick::Rejected => 2,
        Pick::Pending => 1,
        Pick::None => 0,
    };
    let merged = crate::xmp::Labels {
        rating: cur.rating.max(old.rating),
        pick: if rank(old.pick) > rank(cur.pick) { old.pick } else { cur.pick },
        to_delete: cur.to_delete,
    };
    if merged != cur
        && let Err(e) = crate::rating::write(folder, stem, &exts, &[], &merged, false, lib)
    {
        rep.errors.push(tr!("Bewertung übernehmen ({stem}): {e}", stem, e = format!("{e:#}")));
    }
}

pub fn execute(plan: &Plan, preset: &Preset, lib: Option<&Library>, log_dir: Option<&Path>, mut progress: impl FnMut(usize, usize, &Path)) -> Report {
    let mut rep = Report::default();
    let mut log = vec!["alt;neu".to_string()];
    let mut touched: HashSet<PathBuf> = HashSet::new();
    let mut dests: HashSet<PathBuf> = HashSet::new();
    // Aufnahmen, die eine spätere „ersetzt“ (Index → verwerfen)
    let mut replaced: HashSet<usize> = HashSet::new();
    for it in &plan.items {
        if let (Action::KeepIncoming, Some(Conflict { existing: Existing::Planned(j), .. })) = (it.action, &it.conflict) {
            replaced.insert(*j);
        }
    }
    let total = plan.items.len();
    for (i, it) in plan.items.iter().enumerate() {
        progress(i, total, it.src.media.first().map(PathBuf::as_path).unwrap_or(Path::new("")));
        let g = &it.src;
        let forget = |rep: &mut Report, files: &[PathBuf], whole: Option<(&Path, &str)>| {
            if let Some(lib) = lib
                && let Err(e) = library_forget(lib, files, whole)
            {
                rep.errors.push(format!("Library: {e:#}"));
            }
        };
        if replaced.contains(&i) {
            // von einer anderen Aufnahme ersetzt: verwerfen
            let mut files = g.media.clone();
            files.extend(g.sidecars());
            remove(&files, &mut rep);
            forget(&mut rep, &g.media, Some((&g.folder, &g.stem)));
            rep.dropped += 1;
            touched.insert(g.folder.clone());
            continue;
        }
        // Bewertung einer ersetzten Aufnahme, die auf die neue übergehen soll
        let mut carry: Option<crate::xmp::Labels> = None;
        let (stem, only): (String, Option<Vec<PathBuf>>) = match (it.action, &it.conflict) {
            (Action::Skip, _) => {
                rep.skipped += 1;
                continue;
            }
            (Action::Move, _) => (it.dest_stem.clone(), None),
            (Action::KeepBoth, Some(c)) => {
                rep.renamed_both += 1;
                (c.both_stem.clone(), None)
            }
            (Action::KeepBoth, None) => (it.dest_stem.clone(), None),
            (Action::KeepIncoming, c) => {
                if let Some(c @ Conflict { existing: Existing::Disk(files), .. }) = c {
                    // vorhandene Aufnahme ersetzen: deren Dateien in den Papierkorb. Formate, die
                    // nur sie hat, bleiben bei einem Duplikat liegen (gehören dann zur neuen).
                    // Ihre Sidecars bleiben, wenn die neue keine hat; sonst wandert die bessere
                    // Bewertung zur neuen (siehe unten).
                    let mut old: Vec<PathBuf> = files.iter().filter(|f| !kept_on_replace(c, &g.media, f)).cloned().collect();
                    let exts_old = crate::rating::extensions(files);
                    if !g.sidecars().is_empty() {
                        carry = crate::rating::read(&it.dest_folder, &it.dest_stem, &exts_old);
                        old.extend(sidecars_of(&it.dest_folder, &it.dest_stem, files));
                    }
                    remove(&old, &mut rep);
                    if old.iter().any(|p| p.exists()) {
                        rep.errors.push(tr!("{shot}: vorhandene Aufnahme ließ sich nicht entfernen – übersprungen", shot = it.dest_folder.join(&it.dest_stem).display()));
                        continue;
                    }
                    let gone: Vec<PathBuf> = files.iter().filter(|f| !kept_on_replace(c, &g.media, f)).cloned().collect();
                    let whole = gone.len() == files.len();
                    forget(&mut rep, &gone, whole.then_some((it.dest_folder.as_path(), it.dest_stem.as_str())));
                }
                (it.dest_stem.clone(), None)
            }
            (Action::KeepExisting, c) => {
                // diese verwerfen; bei Duplikaten fehlende Dateien und Sidecar zur vorhandenen
                let c = c.as_ref();
                let identical = c.is_some_and(|c| c.identical);
                let missing: Vec<PathBuf> = if identical {
                    g.media.iter().filter(|m| c.is_some_and(|c| c.only_incoming.iter().any(|e| ext_is(m, e)))).cloned().collect()
                } else {
                    Vec::new()
                };
                let (target_folder, target_stem) = match c.map(|c| &c.existing) {
                    Some(Existing::Planned(j)) => (it.dest_folder.clone(), plan.final_stem(*j)),
                    Some(Existing::Preferred { folder, stem, .. }) => (folder.clone(), Some(stem.clone())),
                    _ => (it.dest_folder.clone(), Some(it.dest_stem.clone())),
                };
                let Some(target_stem) = target_stem else {
                    // die andere Aufnahme bleibt liegen: nur verwerfen, wenn nichts Eigenes verloren geht
                    if !missing.is_empty() {
                        rep.skipped += 1;
                        continue;
                    }
                    let mut files = g.media.clone();
                    files.extend(g.sidecars());
                    remove(&files, &mut rep);
                    forget(&mut rep, &g.media, Some((&g.folder, &g.stem)));
                    rep.dropped += 1;
                    touched.insert(g.folder.clone());
                    continue;
                };
                let mut moved = Vec::new();
                if !missing.is_empty() {
                    moved = move_group(g, Some(&missing), &target_folder, &target_stem, false, &mut rep, &mut log);
                    dests.insert(target_folder.clone());
                }
                let mut sidecars = g.sidecars();
                // Sidecar mit Bewertung übernehmen, wenn die vorhandene Aufnahme keins hat
                if identical {
                    let main = crate::xmp::sidecar_path(&g.folder, &g.stem);
                    let dest_main = crate::xmp::sidecar_path(&target_folder, &target_stem);
                    if main.is_file() && !dest_main.exists() && move_file_safe(&main, &dest_main).is_ok() {
                        rep.sidecars += 1;
                        log.push(format!("{};{}", main.display(), dest_main.display()));
                        sidecars.retain(|s| s != &main);
                    }
                }
                let rest: Vec<PathBuf> = g.media.iter().filter(|m| !moved.iter().any(|(a, _)| a == *m)).cloned().collect();
                let mut files = rest.clone();
                files.extend(sidecars);
                remove(&files, &mut rep);
                if let Some(lib) = lib {
                    if !moved.is_empty()
                        && let Err(e) = library_move_group(lib, &moved, &g.folder, &g.stem, &target_folder, &target_stem)
                    {
                        rep.errors.push(format!("Library: {e:#}"));
                    }
                    let gone: Vec<PathBuf> = rest.iter().filter(|p| !p.exists()).cloned().collect();
                    let whole = rest.iter().all(|p| !p.exists()) && moved.is_empty();
                    forget(&mut rep, &gone, whole.then_some((g.folder.as_path(), g.stem.as_str())));
                }
                rep.dropped += 1;
                touched.insert(g.folder.clone());
                continue;
            }
        };
        let moved = move_group(g, only.as_deref(), &it.dest_folder, &stem, true, &mut rep, &mut log);
        if let Some(old) = carry
            && !moved.is_empty()
        {
            carry_labels(&old, &it.dest_folder, &stem, &moved, lib, &mut rep);
        }
        if !moved.is_empty() {
            rep.moved += 1;
            touched.insert(g.folder.clone());
            dests.insert(it.dest_folder.clone());
            if let Some(lib) = lib
                && let Err(e) = library_move_group(lib, &moved, &g.folder, &g.stem, &it.dest_folder, &stem)
            {
                rep.errors.push(format!("Library: {e:#}"));
            }
        }
    }
    progress(total, total, Path::new(""));

    if preset.remove_empty_dirs {
        let mut dirs: Vec<PathBuf> = touched.into_iter().collect();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in dirs {
            let mut cur = d;
            while cur.starts_with(&plan.root) {
                // leer bis auf leere versteckte Hilfsordner (z. B. .greycard)
                let _ = std::fs::read_dir(&cur).map(|rd| {
                    for e in rd.flatten() {
                        if e.file_name().to_string_lossy().starts_with('.') && e.file_type().is_ok_and(|t| t.is_dir()) {
                            let _ = std::fs::remove_dir(e.path());
                        }
                    }
                });
                let empty = std::fs::read_dir(&cur).map(|mut r| r.next().is_none()).unwrap_or(false);
                if !empty || std::fs::remove_dir(&cur).is_err() {
                    break;
                }
                rep.removed_dirs += 1;
                if cur == plan.root {
                    break;
                }
                match cur.parent() {
                    Some(p) => cur = p.to_path_buf(),
                    None => break,
                }
            }
        }
    }
    let mut dests: Vec<PathBuf> = dests.into_iter().collect();
    dests.sort();
    rep.dest_folders = dests;
    // Ereignis der Zielordner als Stichwort
    if let Some(lib) = lib {
        crate::event_keywords::apply_folders_if_enabled(lib, &rep.dest_folders);
    }
    if let Some(dir) = log_dir {
        let _ = std::fs::create_dir_all(dir);
        let f = dir.join(format!("umsortieren-{}.csv", chrono::Local::now().format("%Y%m%d-%H%M%S")));
        match std::fs::write(&f, log.join("\r\n")) {
            Ok(()) => rep.log_file = Some(f),
            Err(e) => log::warn!("Protokoll schreiben: {e}"),
        }
    }
    log::info!(
        "Umsortieren {}: {} verschoben ({} unter neuem Namen), {} verworfen, {} übersprungen, {} Fehler",
        plan.root.display(),
        rep.moved,
        rep.renamed_both,
        rep.dropped,
        rep.skipped,
        rep.errors.len()
    );
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore-resort-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(p: &Path, data: &[u8], secs: u64) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    fn preset(target: &Path) -> Preset {
        Preset { target: target.display().to_string(), folder: "{date:yyyymmdd}[_{event}]".into(), keep_event: true, ..Preset::default() }
    }

    #[test]
    fn split_and_example() {
        assert_eq!(split_template(r"D:\Fotos\Cat\{date:yyyy}\{date:yyyymmdd}[_{event}]"), (r"D:\Fotos\Cat".into(), r"{date:yyyy}\{date:yyyymmdd}[_{event}]".into()));
        assert_eq!(split_template(r"E:\{date:yyyy}"), (r"E:\".into(), "{date:yyyy}".into()));
        let p = Preset::default();
        assert_eq!(p.example().unwrap(), r"D:\Fotos\Fuji XT5\Catalog\2026\12\20261206_Weihnachtsmarkt\20261206_215934_DSCF0064.RAF");
        let bad = Preset { target: "relativ".into(), ..Preset::default() };
        assert!(bad.example().is_err());
        let p = Preset::from_fotosync(r"D:\F\Catalog\{date:yyyy}", r"D:\F\Videos\{date:yyyy}", "{name}", &[]);
        assert_eq!((p.target.as_str(), p.folder.as_str(), p.video_target.as_str()), (r"D:\F\Catalog", "{date:yyyy}", r"D:\F\Videos"));
    }

    #[test]
    fn plans_moves_conflicts_and_duplicates() {
        let base = tmp("plan");
        let src = base.join("alt").join("20261206_Markt");
        let dst = base.join("neu");
        let t = 1_796_550_000; // 2026-12-06 (Dateidatum, keine EXIF)
        // a: einfach verschieben (mit Sidecar)
        file(&src.join("A1.JPG"), b"aaa", t);
        file(&src.join("A1.xmp"), b"<x/>", t);
        // b: Duplikat – am Ziel liegt dieselbe Datei schon
        file(&src.join("B1.JPG"), b"bbb", t);
        file(&src.join("B1.RAF"), b"rawb", t);
        // c: Konflikt mit anderem Inhalt
        file(&src.join("C1.JPG"), b"ccc-neu", t);
        // Kopie in einem Auswahl-Unterordner: Ereignis kommt vom übergeordneten Ordner → Duplikat
        file(&src.join("auswahl").join("A1.JPG"), b"aaa", t);
        let p0 = preset(&dst);
        let plan0 = plan(&src, &p0, |_, _| {}).unwrap();
        let folder = plan0.items[0].dest_folder.clone();
        assert!(folder.to_string_lossy().ends_with("_Markt"), "{folder:?}");
        let stem_b = plan0.items.iter().find(|i| i.src.stem == "B1").unwrap().dest_stem.clone();
        let stem_c = plan0.items.iter().find(|i| i.src.stem == "C1").unwrap().dest_stem.clone();
        file(&folder.join(format!("{stem_b}.JPG")), b"bbb", t);
        file(&folder.join(format!("{stem_c}.JPG")), b"ccc-alt", t);

        let p = plan(&src, &p0, |_, _| {}).unwrap();
        assert_eq!((p.total, p.correct, p.items.len()), (4, 0, 4));
        let sel = p.items.iter().find(|i| i.src.folder.ends_with("auswahl")).unwrap();
        let cs = sel.conflict.as_ref().unwrap();
        assert!(matches!(cs.existing, Existing::Planned(_)) && cs.identical && sel.action == Action::KeepExisting);
        let a = p.items.iter().find(|i| i.src.stem == "A1").unwrap();
        assert!(a.conflict.is_none() && a.action == Action::Move);
        let b = p.items.iter().find(|i| i.src.stem == "B1").unwrap();
        let cb = b.conflict.as_ref().unwrap();
        assert!(cb.identical && cb.only_incoming == ["RAF"] && b.action == Action::KeepExisting);
        let c = p.items.iter().find(|i| i.src.stem == "C1").unwrap();
        let cc = c.conflict.clone().unwrap();
        assert!(!cc.identical && c.action == Action::KeepBoth && cc.both_stem.ends_with("_1"));
        assert_eq!((p.conflicts(), p.duplicates()), (3, 2));
        // Duplikat: nur das JPG kommt in den Papierkorb, das RAF wandert zur vorhandenen Aufnahme
        assert_eq!(p.to_trash(), vec![src.join("B1.JPG"), src.join("auswahl").join("A1.JPG")]);

        // Ausführen ohne Papierkorb (der Test soll nichts in den echten Papierkorb legen):
        let mut p = p;
        for it in &mut p.items {
            if it.action == Action::KeepExisting {
                it.action = Action::Skip;
            }
        }
        let rep = execute(&p, &p0, None, None, |_, _, _| {});
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!((rep.moved, rep.renamed_both, rep.skipped, rep.sidecars), (2, 1, 2, 1));
        let a_stem = &p.items.iter().find(|i| i.src.stem == "A1").unwrap().dest_stem;
        assert!(folder.join(format!("{a_stem}.JPG")).is_file());
        assert!(folder.join(format!("{a_stem}.xmp")).is_file());
        assert_eq!(std::fs::read(folder.join(format!("{stem_c}.JPG"))).unwrap(), b"ccc-alt");
        assert_eq!(std::fs::read(folder.join(format!("{}.JPG", cc.both_stem))).unwrap(), b"ccc-neu");
        assert!(src.join("B1.JPG").is_file(), "übersprungen bleibt liegen");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fixed_event_overrides_folder_name() {
        let base = tmp("event");
        let src = base.join("alt").join("20261206_Markt");
        file(&src.join("A1.JPG"), b"a", 1_796_550_000);
        let p0 = preset(&base.join("neu"));
        assert!(p0.uses_event());
        assert!(!Preset { folder: "{date:yyyy}".into(), file_name: "{name}".into(), ..p0.clone() }.uses_event());
        let p = plan_with_event(&src, &p0, "Weihnachtsmarkt", |_, _| {}).unwrap();
        assert!(p.items[0].dest_folder.to_string_lossy().ends_with("_Weihnachtsmarkt"));
        assert_eq!(p.items[0].event, "Weihnachtsmarkt");
        let p = plan_with_event(&src, &p0, " ", |_, _| {}).unwrap();
        assert!(p.items[0].dest_folder.to_string_lossy().ends_with("_Markt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn keeps_subfolders_on_request() {
        let base = tmp("subkeep");
        let src = base.join("alt").join("20261206_Markt");
        let t = 1_796_550_000;
        file(&src.join("A1.JPG"), b"a", t);
        file(&src.join("auswahl").join("gruppe").join("B1.JPG"), b"b", t);
        let p0 = preset(&base.join("neu"));
        let p = plan(&src, &p0, |_, _| {}).unwrap();
        let b = p.items.iter().find(|i| i.src.stem == "B1").unwrap();
        assert!(!b.dest_folder.to_string_lossy().contains("auswahl"));
        let p = plan(&src, &Preset { keep_subfolders: true, ..p0 }, |_, _| {}).unwrap();
        let a = p.items.iter().find(|i| i.src.stem == "A1").unwrap();
        let b = p.items.iter().find(|i| i.src.stem == "B1").unwrap();
        assert_eq!(b.dest_folder, a.dest_folder.join("auswahl").join("gruppe"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn finds_duplicates_in_preferred_folders() {
        let base = tmp("prefdup");
        let src = base.join("alt").join("20261206_Markt");
        let archiv = base.join("archiv").join("2026");
        let t = 1_796_550_000;
        file(&src.join("A1.JPG"), b"aaaa-jpg", t);
        file(&src.join("A1.RAF"), b"aaaa-raw-data", t);
        file(&src.join("B1.JPG"), b"bbbb-jpg", t);
        file(&archiv.join("Markt_A1.JPG"), b"aaaa-jpg", t);
        let lib = Library::open(Path::new(":memory:")).unwrap();
        for f in [archiv.join("Markt_A1.JPG")] {
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, ?3, 'JPG', 'jpeg', ?4, 0)",
                    params![f.to_string_lossy(), f.parent().unwrap().to_string_lossy(), f.file_stem().unwrap().to_string_lossy(), 8],
                )
                .unwrap();
        }
        let p0 = preset(&base.join("neu"));
        let mut p = plan(&src, &p0, |_, _| {}).unwrap();
        assert_eq!(p.conflicts(), 0);
        // ohne bevorzugte Ordner nichts
        assert_eq!(mark_preferred_duplicates(&mut p, &lib, &[]).unwrap(), 0);
        assert_eq!(mark_preferred_duplicates(&mut p, &lib, &[base.join("archiv")]).unwrap(), 1);
        let a = p.items.iter().find(|i| i.src.stem == "A1").unwrap();
        let c = a.conflict.as_ref().unwrap();
        assert!(matches!(&c.existing, Existing::Preferred { stem, .. } if stem == "Markt_A1"));
        assert_eq!((c.identical, c.only_incoming.clone(), a.action), (true, vec!["RAF".to_string()], Action::KeepExisting));
        assert_eq!(p.to_trash(), vec![src.join("A1.JPG")]);
        // ausführen: JPG in den Papierkorb, RAF wandert ins Archiv, B1 wird einsortiert
        let rep = execute(&p, &p0, None, None, |_, _, _| {});
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert!(archiv.join("Markt_A1.RAF").is_file());
        assert!(!src.join("A1.JPG").exists() && !src.join("A1.RAF").exists());
        assert_eq!(rep.moved, 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn moves_shots_into_folder_without_overwriting() {
        let base = tmp("moveshots");
        let a = base.join("a");
        let b = base.join("b");
        let t = 1_796_550_000;
        file(&a.join("X1.JPG"), b"x-jpg", t);
        file(&a.join("X1.RAF"), b"x-raw", t);
        file(&a.join("X1.xmp"), b"<xmp/>", t);
        file(&a.join("Y1.JPG"), b"y-a", t);
        file(&b.join("Y1.JPG"), b"y-b", t);
        let g = |stem: &str, media: Vec<PathBuf>| SrcGroup { folder: a.clone(), stem: stem.into(), media, video: false, taken: None };
        let shots = vec![g("X1", vec![a.join("X1.JPG"), a.join("X1.RAF")]), g("Y1", vec![a.join("Y1.JPG")])];
        let rep = move_shots(&shots, &b, None, |_, _, _| {});
        assert_eq!((rep.moved, rep.skipped, rep.sidecars), (1, 1, 1));
        assert!(b.join("X1.JPG").is_file() && b.join("X1.RAF").is_file() && b.join("X1.xmp").is_file());
        assert!(!a.join("X1.JPG").exists());
        assert_eq!(std::fs::read(b.join("Y1.JPG")).unwrap(), b"y-b", "nichts überschrieben");
        assert!(a.join("Y1.JPG").is_file());
        assert_eq!(rep.errors.len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn two_sources_same_target_and_correct_ones() {
        let base = tmp("same");
        let dir = base.join("20261206");
        let t = 1_796_550_000;
        let p0 = Preset { target: base.display().to_string(), folder: "{date:yyyymmdd}".into(), file_name: "{date:yyyymmdd}_{name}".into(), ..Preset::default() };
        // schon richtig benannt + alte Kopie mit Originalnamen (gleicher Inhalt)
        file(&dir.join("20261206_DSCF0001.RAF"), b"raw1", t);
        file(&dir.join("DSCF0001.RAF"), b"raw1", t);
        // zwei neue Aufnahmen mit demselben Ziel aus verschiedenen Ordnern
        file(&base.join("x").join("DSCF0002.JPG"), b"j2", t);
        file(&base.join("y").join("DSCF0002.JPG"), b"j2-anders", t);
        let p = plan(&base, &p0, |_, _| {}).unwrap();
        assert_eq!((p.total, p.correct), (4, 1));
        let old = p.items.iter().find(|i| i.src.stem == "DSCF0001").unwrap();
        let c = old.conflict.as_ref().unwrap();
        assert!(matches!(c.existing, Existing::Disk(_)) && c.identical && old.action == Action::KeepExisting);
        let y = p.items.iter().find(|i| i.src.folder.ends_with("y")).unwrap();
        let cy = y.conflict.as_ref().unwrap();
        assert!(matches!(cy.existing, Existing::Planned(_)) && !cy.identical && y.action == Action::KeepBoth);
        let yi = p.items.iter().position(|i| i.src.folder.ends_with("y")).unwrap();
        // eine weitere Kopie von y vergleicht sich mit y (nicht nochmals „beide behalten“)
        file(&base.join("z").join("DSCF0002.JPG"), b"j2-anders", t);
        let p = plan(&base, &p0, |_, _| {}).unwrap();
        let z = p.items.iter().find(|i| i.src.folder.ends_with("z")).unwrap();
        let cz = z.conflict.as_ref().unwrap();
        assert!(cz.identical && z.action == Action::KeepExisting, "{cz:?}");
        let Existing::Planned(j) = cz.existing else { panic!() };
        assert!(p.items[j].src.folder.ends_with("y") || p.items[j].src.folder.ends_with("x"));
        assert_eq!(p.final_stem(yi), Some(p.items[yi].conflict.as_ref().unwrap().both_stem.clone()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn library_follows_group_move() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        lib.conn.execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES ('D:\\a\\X.JPG', 'D:\\a', 'X', 'JPG', 'jpeg', 1, 0)", []).unwrap();
        lib.conn.execute("INSERT INTO labels (folder, stem, rating) VALUES ('D:\\a', 'X', 4)", []).unwrap();
        library_move_group(&lib, &[(PathBuf::from(r"D:\a\X.JPG"), PathBuf::from(r"D:\b\Y.JPG"))], Path::new(r"D:\a"), "X", Path::new(r"D:\b"), "Y").unwrap();
        let (p, s): (String, String) = lib.conn.query_row("SELECT path, stem FROM files", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((p.as_str(), s.as_str()), (r"D:\b\Y.JPG", "Y"));
        let r: i64 = lib.conn.query_row("SELECT rating FROM labels WHERE folder = 'D:\\b' AND stem = 'Y'", [], |r| r.get(0)).unwrap();
        assert_eq!(r, 4);
        library_forget(&lib, &[PathBuf::from(r"D:\b\Y.JPG")], Some((Path::new(r"D:\b"), "Y"))).unwrap();
        let n: i64 = lib.conn.query_row("SELECT count(*) FROM labels", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    fn side(px: Option<(u32, u32)>, bytes: u64, raw: bool) -> SideInfo {
        SideInfo { pixels: px, bytes, raw }
    }

    #[test]
    fn better_resolution_rule() {
        let small = side(Some((4000, 3000)), 5_000_000, false);
        let big = side(Some((6000, 4000)), 4_000_000, false);
        // mehr Pixel gewinnt, auch bei kleinerer Datei
        assert_eq!(better_incoming(&small, &big), Some(true));
        assert_eq!(better_incoming(&big, &small), Some(false));
        // gleiche Pixel: RAW vor JPG, dann die größere Datei
        let raw = side(Some((6000, 4000)), 1_000, true);
        assert_eq!(better_incoming(&big, &raw), Some(true));
        let bigger_file = side(Some((6000, 4000)), 9_000_000, false);
        assert_eq!(better_incoming(&big, &bigger_file), Some(true));
        // unbekannte Pixel (Video, unlesbar) verlieren gegen bekannte
        assert_eq!(better_incoming(&side(None, 99_000_000, false), &small), Some(true));
        // völlig gleich: gleichwertig
        assert_eq!(better_incoming(&big, &big), None);
    }

    #[test]
    fn side_info_reads_pixels_and_raw() {
        let base = tmp("side");
        let jpg = base.join("A.JPG");
        image::RgbImage::new(64, 48).save(&jpg).unwrap();
        file(&base.join("A.RAF"), b"kein echtes raw", 1_796_550_000);
        let s = SideInfo::of(&[jpg.clone(), base.join("A.RAF")]);
        assert_eq!(s.pixels, Some((64, 48)));
        assert!(s.raw);
        assert!(s.bytes > 15);
        assert_eq!(SideInfo::of(&[base.join("fehlt.JPG")]), SideInfo::default());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Plan mit drei Konflikten am Ziel: (0) Duplikat, am Ziel zusätzlich ein RAF; (1) verschieden,
    /// neue größer; (2) verschieden, vorhandene größer.
    fn conflict_plan(base: &Path) -> (Plan, PathBuf) {
        let src = base.join("alt");
        let dst = base.join("neu");
        let t = 1_796_550_000;
        file(&src.join("D1.JPG"), b"dup", t);
        image::RgbImage::new(80, 60).save(src.join("N1.JPG")).unwrap();
        image::RgbImage::new(40, 30).save(src.join("V1.JPG")).unwrap();
        let p0 = Preset { target: dst.display().to_string(), folder: "ziel".into(), file_name: "{name}".into(), ..Preset::default() };
        let folder = plan(&src, &p0, |_, _| {}).unwrap().items[0].dest_folder.clone();
        file(&folder.join("D1.JPG"), b"dup", t);
        file(&folder.join("D1.RAF"), b"nur-am-ziel", t);
        image::RgbImage::new(40, 30).save(folder.join("N1.JPG")).unwrap();
        image::RgbImage::new(80, 60).save(folder.join("V1.JPG")).unwrap();
        let mut p = plan(&src, &p0, |_, _| {}).unwrap();
        p.items.sort_by(|a, b| a.src.stem.cmp(&b.src.stem));
        p.measure_sides();
        (p, folder)
    }

    #[test]
    fn best_action_and_keep_new_are_safe() {
        let base = tmp("best");
        let (mut p, folder) = conflict_plan(&base);
        let stems: Vec<&str> = p.items.iter().map(|i| i.src.stem.as_str()).collect();
        assert_eq!(stems, ["D1", "N1", "V1"]);
        assert!(p.items[0].conflict.as_ref().unwrap().identical);
        assert_eq!(p.items[1].conflict.as_ref().unwrap().sides[1].pixels, Some((80, 60)));
        // beste Auflösung: Duplikat bleibt vorhanden, N1 nimmt die neue, V1 die vorhandene
        let best: Vec<_> = (0..3).map(|i| p.best_action(i)).collect();
        assert_eq!(best, [Some(Action::KeepExisting), Some(Action::KeepIncoming), Some(Action::KeepExisting)]);
        // „neue behalten“ beim Duplikat: das RAF am Ziel hat die neue nicht – es bleibt liegen
        assert!(p.keep_incoming_ok(0));
        p.items[0].action = Action::KeepIncoming;
        let trash = p.to_trash();
        assert!(trash.contains(&folder.join("D1.JPG")));
        assert!(!trash.contains(&folder.join("D1.RAF")), "{trash:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn keep_new_blocked_where_unique_files_would_go() {
        let mut p = Plan::default();
        let item = |stem: &str, exts: &[&str], conflict: Option<Conflict>| Item {
            src: SrcGroup { folder: PathBuf::from(r"C:\q"), stem: stem.into(), media: exts.iter().map(|e| PathBuf::from(format!(r"C:\q\{stem}.{e}"))).collect(), video: false, taken: None },
            dest_folder: PathBuf::from(r"C:\z"),
            dest_stem: "X".into(),
            event: String::new(),
            conflict,
            action: Action::KeepExisting,
        };
        let c = |existing, identical| Some(Conflict { existing, identical, only_incoming: vec![], both_stem: "X_1".into(), sides: Default::default() });
        p.items.push(item("A", &["JPG", "RAF"], None));
        // B ist byte-gleich zu A, hat aber kein RAF: A ganz zu verwerfen verlöre das RAF
        p.items.push(item("B", &["JPG"], c(Existing::Planned(0), true)));
        // C hat alle Formate von A
        p.items.push(item("C", &["jpg", "raf"], c(Existing::Planned(0), true)));
        // D ist verschieden: bewusst ersetzen geht
        p.items.push(item("D", &["JPG"], c(Existing::Planned(0), false)));
        p.items.push(item("E", &["JPG"], c(Existing::Preferred { folder: PathBuf::from(r"C:"), stem: "E".into(), files: vec![] }, true)));
        let ok: Vec<bool> = (0..5).map(|i| p.keep_incoming_ok(i)).collect();
        assert_eq!(ok, [false, false, true, true, false]);
        // set_action hält sich daran
        assert!(!p.set_action(1, Action::KeepIncoming));
        assert!(p.set_action(3, Action::KeepIncoming));
        assert!(!p.set_action(3, Action::KeepIncoming), "unverändert");
        assert!(!p.set_action(0, Action::Skip), "ohne Konflikt nichts zu entscheiden");
        assert!(p.set_action(4, Action::KeepBoth));
        assert_eq!(p.proposed_action(3), Some(Action::KeepBoth));
        assert_eq!(p.proposed_action(4), Some(Action::KeepExisting));
    }

    #[test]
    fn replaced_rating_carries_over() {
        let base = tmp("carry");
        let jpg = base.join("X.JPG");
        file(&jpg, b"neu", 1_796_550_000);
        let old = crate::xmp::Labels { rating: 4, pick: crate::xmp::Pick::Accepted, to_delete: false };
        let mut rep = Report::default();
        carry_labels(&old, &base, "X", &[(PathBuf::from(r"C:\q\X.JPG"), jpg.clone())], None, &mut rep);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let l = crate::rating::read(&base, "X", &["JPG".to_string()]).unwrap();
        assert_eq!((l.rating, l.pick), (4, crate::xmp::Pick::Accepted));
        // schlechtere alte Bewertung ändert nichts
        let low = crate::xmp::Labels { rating: 1, ..Default::default() };
        carry_labels(&low, &base, "X", &[(PathBuf::from(r"C:\q\X.JPG"), jpg)], None, &mut rep);
        assert_eq!(crate::rating::read(&base, "X", &["JPG".to_string()]).unwrap().rating, 4);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn photo_with_video_of_same_name_counts_as_photo() {
        let g = group_media(vec![PathBuf::from(r"C:\q\A.jpg"), PathBuf::from(r"C:\q\A.mp4"), PathBuf::from(r"C:\q\B.mp4"), PathBuf::from(r"C:\q\C.JPG")]);
        let video = |stem: &str| g.iter().find(|x| x.stem == stem).map(|x| x.video);
        assert_eq!(video("A"), Some(false), "Foto + Video: Datum und Ziel vom Foto");
        assert_eq!(video("B"), Some(true));
        assert_eq!(video("C"), Some(false));
        let a = g.iter().find(|x| x.stem == "A").unwrap();
        assert_eq!(a.media.len(), 2);
        assert!(primary(&a.media).to_string_lossy().ends_with("A.jpg"));
    }
}
