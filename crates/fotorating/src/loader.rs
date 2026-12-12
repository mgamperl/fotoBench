//! Hintergrund-Lader: Vorschauen erzeugen/laden, Originale dekodieren,
//! Bildinformationen und Qualitäts-Analyse (`fotocore::quality`, samt Serien des Ordners). Aufträge haben Prioritäten; der
//! UI-Thread fordert jedes Bild pro Frame neu an und verwirft Veraltetes.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use eframe::egui::{self, ColorImage};
use fotocore::preview;

use crate::db::Analysis;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// Miniatur aus dem Cache (400 px)
    Thumb,
    /// Bildschirmvorschau aus dem Cache (2560 px)
    Screen,
    /// Original in voller Auflösung (JPG bzw. eingebettetes JPEG der RAF)
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Job {
    Image(PathBuf, Level),
    Info(PathBuf),
    Analyze(PathBuf),
}

/// Abmessungen des Originals (gedreht) und Fokuspunkt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    pub size: [u32; 2],
    pub focus: Option<(f32, f32)>,
    pub manual: bool,
    pub af_mode: Option<u16>,
    /// Videos: Dauer in Sekunden (falls bekannt)
    pub duration: Option<f64>,
}

pub enum Done {
    Image { path: PathBuf, level: Level, result: Result<ColorImage, String> },
    Info { path: PathBuf, result: Result<Info, String> },
    /// Analyse einer Aufnahme; `folder` = alle gespeicherten Qualitätswerte des Ordners
    /// (Name, Zeile) – die Serienränge der Nachbarn können sich mit geändert haben.
    Analysis { path: PathBuf, result: Result<(Analysis, fotocore::quality::Row), String>, folder: Option<(PathBuf, Vec<(String, fotocore::quality::Row)>)> },
}

struct State {
    pending: HashMap<Job, i64>,
    running: HashSet<Job>,
    stop: bool,
    /// Keine neuen Aufträge starten (z. B. während ein Ordner umbenannt wird)
    paused: bool,
}

/// Hält die Lader an, solange er lebt (siehe [`Loader::pause`]).
pub struct Pause(Arc<Shared>);

impl Drop for Pause {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().paused = false;
        self.0.cv.notify_all();
    }
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
}

pub struct Loader {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
}

impl Loader {
    pub fn new(ctx: egui::Context, threads: usize) -> Loader {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { pending: HashMap::new(), running: HashSet::new(), stop: false, paused: false }),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::channel();
        for i in 0..threads.max(1) {
            let shared = shared.clone();
            let tx = tx.clone();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name(format!("loader-{i}"))
                .spawn(move || worker(shared, tx, ctx))
                .expect("Lader-Thread");
        }
        Loader { shared, rx }
    }

    /// Ersetzt die wartenden Aufträge durch `wanted` (Plan dieses Frames, höher = früher) unter einer einzigen
    /// Sperre: Nicht mehr Gebrauchtes fällt weg, Neues kommt dazu, Prioritäten werden angehoben.
    pub fn replace(&self, wanted: HashMap<Job, i64>) {
        let mut st = self.shared.state.lock().unwrap();
        st.pending.retain(|j, _| wanted.contains_key(j));
        let mut new = false;
        for (job, prio) in wanted {
            if st.running.contains(&job) {
                continue;
            }
            let e = st.pending.entry(job).or_insert_with(|| {
                new = true;
                prio
            });
            if *e < prio {
                *e = prio;
            }
        }
        drop(st);
        if new {
            self.shared.cv.notify_all();
        }
    }


    /// Startet keine neuen Aufträge mehr und wartet (höchstens `max`), bis die laufenden
    /// fertig sind – danach hält kein Lader mehr eine Bilddatei offen. Windows verweigert
    /// das Umbenennen eines Ordners, solange irgendeine Datei darin geöffnet ist.
    pub fn pause(&self, max: std::time::Duration) -> Pause {
        let until = std::time::Instant::now() + max;
        let mut st = self.shared.state.lock().unwrap();
        st.paused = true;
        while !st.running.is_empty() {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                log::warn!("Lader pausieren: {} Auftrag/Aufträge laufen noch", st.running.len());
                break;
            }
            st = self.shared.cv.wait_timeout(st, left).unwrap().0;
        }
        Pause(self.shared.clone())
    }

    pub fn busy(&self) -> usize {
        let st = self.shared.state.lock().unwrap();
        st.pending.len() + st.running.len()
    }

    pub fn try_recv(&self) -> Option<Done> {
        self.rx.try_recv().ok()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stop = true;
        self.shared.cv.notify_all();
    }
}

fn worker(shared: Arc<Shared>, tx: Sender<Done>, ctx: egui::Context) {
    let mut lib: Option<fotocore::library::Library> = None;
    loop {
        let job = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.stop {
                    return;
                }
                if st.paused {
                    st = shared.cv.wait(st).unwrap();
                    continue;
                }
                if let Some(job) = st.pending.iter().max_by_key(|(_, p)| **p).map(|(j, _)| j.clone()) {
                    st.pending.remove(&job);
                    st.running.insert(job.clone());
                    break job;
                }
                st = shared.cv.wait(st).unwrap();
            }
        };
        let done = match &job {
            Job::Image(path, level) => {
                let result = load_image(path, *level, &mut lib, ctx.input(|i| i.max_texture_side)).map_err(|e| format!("{e:#}"));
                if let Err(e) = &result {
                    log::warn!("{} ({level:?}): {e}", path.display());
                }
                Done::Image { path: path.clone(), level: *level, result }
            }
            Job::Info(path) => Done::Info { path: path.clone(), result: info(path).map_err(|e| format!("{e:#}")) },
            Job::Analyze(path) => match open_lib(&mut lib) {
                Some(lib) => {
                    let (result, folder) = match analyze_quality(lib, path) {
                        Ok((a, row, folder)) => (Ok((a, row)), folder),
                        Err(e) => {
                            log::warn!("Qualität {}: {e:#}", path.display());
                            (Err(format!("{e:#}")), None)
                        }
                    };
                    Done::Analysis { path: path.clone(), result, folder }
                }
                None => Done::Analysis { path: path.clone(), result: Err("Library nicht geöffnet".into()), folder: None },
            },
        };
        shared.state.lock().unwrap().running.remove(&job);
        // pause() wartet darauf, dass nichts mehr läuft
        shared.cv.notify_all();
        if tx.send(done).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn open_lib(lib: &mut Option<fotocore::library::Library>) -> Option<&fotocore::library::Library> {
    if lib.is_none() {
        *lib = fotocore::library::Library::open_default().map_err(|e| log::warn!("Library: {e:#}")).ok();
    }
    lib.as_ref()
}

/// Sorgt dafür, dass die Cache-Vorschau der Stufe existiert (erzeugt sie bei Bedarf) und
/// gibt ihren Pfad zurück. Für die Miniatur entsteht nur die Miniatur – die
/// Bildschirmvorschau zieht fotoSync im Hintergrund nach, oder sie entsteht hier, sobald
/// das Bild angeklickt wird (die Bildschirmstufe hat dann hohe Priorität).
fn ensure_preview(path: &Path, level: Level, lib: &mut Option<fotocore::library::Library>) -> Result<PathBuf> {
    let (t, s) = preview::preview_paths(path);
    let screen = level == Level::Screen;
    let file = if screen { s } else { t };
    if file.is_file() {
        return Ok(file);
    }
    let outcome = if screen { preview::generate_screen(path) } else { preview::generate_thumb(path) };
    // Erzeugt evtl. gleichzeitig fotoSync dieselbe Vorschau – dann zählt, dass sie jetzt da ist.
    let state = match &outcome {
        Ok(preview::Outcome::Created) => "ok",
        Ok(preview::Outcome::Unsupported) => "unsupported",
        Err(_) if file.is_file() => "ok",
        Err(_) => "failed",
    };
    if let Some(lib) = open_lib(lib) {
        if let Ok(Some(id)) = lib.file_id(path) {
            // Die Bildschirmvorschau bringt die Miniatur mit (generate_screen)
            let _ = lib.set_preview_state(id, state);
            if screen {
                let _ = lib.set_screen_state(id, state);
            }
        }
    }
    match outcome {
        Ok(preview::Outcome::Created) => Ok(file),
        Ok(preview::Outcome::Unsupported) => bail!("Format ohne Vorschau"),
        Err(_) if file.is_file() => Ok(file),
        Err(e) => Err(e),
    }
}

fn to_color_image(img: image::DynamicImage) -> ColorImage {
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

fn load_image(path: &Path, level: Level, lib: &mut Option<fotocore::library::Library>, max_side: usize) -> Result<ColorImage> {
    let img = match level {
        Level::Thumb | Level::Screen => {
            let file = ensure_preview(path, level, lib)?;
            let bytes = std::fs::read(&file).with_context(|| format!("{} lesen", file.display()))?;
            preview::decode_jpeg(&bytes)?
        }
        Level::Full => preview::decode_source(path)?.ok_or_else(|| anyhow!("Format wird nicht unterstützt"))?,
    };
    let img = if max_side > 0 && img.width().max(img.height()) as usize > max_side {
        img.resize(max_side as u32, max_side as u32, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    Ok(to_color_image(img))
}

/// Kopf der JPEG-Daten (für EXIF und Abmessungen): bei JPG die ersten 512 KB,
/// bei RAF der Anfang des eingebetteten JPEG.
pub fn jpeg_head(path: &Path) -> Result<Vec<u8>> {
    const HEAD: u64 = 512 * 1024;
    let mut f = std::fs::File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    let mut magic = [0u8; 92];
    let n = f.read(&mut magic)?;
    let (off, len) = if n == 92 && &magic[..15] == b"FUJIFILMCCD-RAW" {
        (u32::from_be_bytes(magic[84..88].try_into().unwrap()) as u64, u32::from_be_bytes(magic[88..92].try_into().unwrap()) as u64)
    } else if n >= 3 && magic[..3] == [0xFF, 0xD8, 0xFF] {
        (0, u64::MAX)
    } else {
        bail!("kein JPEG/RAF");
    };
    f.seek(SeekFrom::Start(off))?;
    let mut buf = Vec::new();
    f.take(len.min(HEAD)).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Abmessungen aus dem SOF-Segment.
fn sof_size(jpeg: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2;
    while pos + 9 < jpeg.len() {
        if jpeg[pos] != 0xFF {
            return None;
        }
        let m = jpeg[pos + 1];
        if m == 0xFF {
            pos += 1;
            continue;
        }
        if (0xD0..=0xD9).contains(&m) || m == 0x01 {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([jpeg[pos + 5], jpeg[pos + 6]]) as u32;
            let w = u16::from_be_bytes([jpeg[pos + 7], jpeg[pos + 8]]) as u32;
            return Some((w, h));
        }
        pos += 2 + len;
    }
    None
}

fn orientation(jpeg: &[u8]) -> u16 {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(jpeg))
        .ok()
        .and_then(|e| e.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)))
        .unwrap_or(1) as u16
}

pub fn info(path: &Path) -> Result<Info> {
    if fotocore::group::is_video(path) {
        // Videos: Größe und Dauer über die Windows-Shell (sonst nur das Seitenverhältnis 16:9)
        let v = fotocore::video::info(path);
        return Ok(Info { size: v.size.unwrap_or([16, 9]), focus: None, manual: false, af_mode: None, duration: v.duration });
    }
    if preview::is_png(path) {
        let (w, h) = image::image_dimensions(path).with_context(|| format!("{} lesen", path.display()))?;
        return Ok(Info { size: [w, h], focus: None, manual: false, af_mode: None, duration: None });
    }
    let head = jpeg_head(path)?;
    let (w, h) = sof_size(&head).ok_or_else(|| anyhow!("Abmessungen nicht lesbar"))?;
    let o = orientation(&head);
    let size = if (5..=8).contains(&o) { [h, w] } else { [w, h] };
    let focus = fotocore::focus::from_jpeg(&head);
    Ok(Info {
        size,
        focus: focus.map(|f| f.relative()),
        manual: focus.map(|f| f.is_manual()).unwrap_or(false),
        af_mode: focus.and_then(|f| f.af_mode),
        duration: None,
    })
}

// ---------------------------------------------------------------------------
// Qualität
// ---------------------------------------------------------------------------

/// Misst eine Aufnahme (falls die gespeicherte Messung nicht aktuell ist), aktualisiert die
/// Serien ihres Ordners und füllt weiter die Tabelle `analysis` (Fokuspunkt). Gibt die
/// Analyse, die Qualität und – nach einer neuen Messung – alle Werte des Ordners zurück.
#[allow(clippy::type_complexity)]
fn analyze_quality(lib: &fotocore::library::Library, path: &Path) -> Result<(Analysis, fotocore::quality::Row, Option<(PathBuf, Vec<(String, fotocore::quality::Row)>)>)> {
    use fotocore::quality;
    let (folder, stem): (String, String) = lib
        .conn
        .query_row("SELECT folder, stem FROM files WHERE path = ?1", [path.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?)))
        .with_context(|| format!("{} nicht in der Library", path.display()))?;
    if quality::is_current(&lib.conn, &folder, &stem)? {
        let row = quality::get(&lib.conn, &folder, &stem)?.unwrap_or_default();
        let focus = fotocore::focus::read(path);
        let a = Analysis { focus: focus.map(|f| f.relative()), manual: focus.is_some_and(|f| f.is_manual()), sharp_focus: row.m.and_then(|m| m.sharp_focus), sharp_max: row.m.map(|m| m.sharp_max) };
        return Ok((a, row, None));
    }
    let r = quality::analyze(&lib.conn, &folder, &stem, path)?;
    quality::update_series(&lib.conn, &folder)?;
    let a = Analysis { focus: r.focus, manual: r.manual, sharp_focus: r.m.and_then(|m| m.sharp_focus), sharp_max: r.m.map(|m| m.sharp_max) };
    if let Err(e) = crate::db::store_analysis(lib, path, &a) {
        log::warn!("Analyse speichern: {e:#}");
    }
    let rows = quality::load_folder(&lib.conn, &folder)?;
    let row = rows.iter().find(|(s, _)| s.eq_ignore_ascii_case(&stem)).map(|(_, r)| *r).unwrap_or_default();
    Ok((a, row, Some((PathBuf::from(folder), rows))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_ersetzt_plan() {
        let loader = Loader::new(egui::Context::default(), 1);
        // angehalten: nichts wird abgearbeitet, der Plan bleibt sichtbar
        let _pause = loader.pause(std::time::Duration::from_secs(1));
        let job = |n: &str| Job::Info(PathBuf::from(n));
        loader.replace(HashMap::from([(job("a"), 1), (job("b"), 5)]));
        loader.replace(HashMap::from([(job("b"), 3), (job("c"), 7)]));
        let st = loader.shared.state.lock().unwrap();
        // a fällt weg, b behält die höhere Priorität, c kommt dazu
        assert_eq!(st.pending.len(), 2);
        assert_eq!(st.pending.get(&job("b")), Some(&5));
        assert_eq!(st.pending.get(&job("c")), Some(&7));
    }

    #[test]
    fn sof_parsing() {
        let j = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0x14, 0x20, 0x1E, 0x30, 3, 0, 0, 0];
        assert_eq!(sof_size(&j), Some((0x1E30, 0x1420)));
    }

    /// PNG wird eingelesen, gruppiert, angezeigt und analysiert; ein aus der Library
    /// entfernter Unterordner kommt beim erneuten Einlesen des Library-Ordners nicht zurück.
    #[test]
    fn png_scan_and_removed_folder() {
        use crate::db;
        use fotocore::library::{Kind, Library};
        let d = std::env::temp_dir().join(format!("fotorating-png-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let root = d.join("Bilder");
        let sub = root.join("Screenshots");
        std::fs::create_dir_all(&sub).unwrap();
        image::RgbaImage::from_pixel(30, 20, image::Rgba([10, 200, 30, 128])).save(root.join("Grafik.png")).unwrap();
        image::RgbaImage::new(8, 8).save(sub.join("S1.PNG")).unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();

        assert_eq!(db::scan_root(&lib, &root, |_, _| {}).unwrap(), 2);
        // der Ordner zeigt auch die Unterordner (Screenshots\S1.PNG)
        let mut gs = db::load_groups(&lib, &db::Source::Folder(root.clone()), &fotocore::album::Query::default()).unwrap();
        assert_eq!(gs.len(), 2);
        gs.retain(|g| g.stem == "Grafik");
        assert_eq!(gs[0].members[0].kind, Kind::Png);
        let shown = gs[0].display(false).unwrap().to_path_buf();
        assert_eq!(shown, root.join("Grafik.png"));
        assert_eq!(gs[0].display(true).unwrap(), shown);
        assert_eq!(info(&shown).unwrap().size, [30, 20]);
        let (_, q, folder) = analyze_quality(&lib, &shown).unwrap();
        assert!(q.m.is_some());
        assert_eq!(folder.unwrap().1.len(), 1);
        let img = load_image(&shown, Level::Full, &mut None, 0).unwrap();
        assert_eq!(img.resolution(), [30, 20]);

        // Unterordner aus der Library entfernen: Dateien bleiben, Neu-Einlesen holt ihn nicht zurück
        assert_eq!(db::folders(&lib).unwrap().len(), 2);
        assert_eq!(lib.remove_folder(&sub).unwrap(), 1);
        assert!(sub.join("S1.PNG").is_file());
        assert_eq!(db::scan_root(&lib, &root, |_, _| {}).unwrap(), 0);
        assert_eq!(db::folders(&lib).unwrap().len(), 1);
        // ausdrücklich selbst eingelesen: wieder da
        assert_eq!(db::scan_root(&lib, &sub, |_, _| {}).unwrap(), 1);
        // Library-Ordner entfernen: kommt beim nächsten Start (Scan aller Wurzeln) nicht wieder
        lib.remove_folder(&root).unwrap();
        assert!(db::roots(&lib).unwrap().is_empty());
        assert!(db::folders(&lib).unwrap().is_empty());
        assert!(root.join("Grafik.png").is_file());
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }
}
