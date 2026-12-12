//! Gesichter-Scan im Hintergrund: Modelle laden, Gesichtsregionen aus Sidecars
//! einlesen, neue/geänderte Aufnahmen untersuchen (Bilder in mehreren Threads dekodieren,
//! Inferenz in einem), Vorschläge neu berechnen. Abbrechbar, mit Fortschritt.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use anyhow::{anyhow, Result};
use fotocore::faces::{self, Detected, FaceBox, Scope, SuggestParams, Target};
use fotocore::library::Library;
use fotocore::tk;
use fotocore::xmp_faces::{self, GroupFiles};
use image::DynamicImage;

use crate::detect::RawFace;
use crate::engine::Engine;
use crate::{models, MODEL_ID};

/// Längste Kante des Analysebildes.
pub const ANALYSIS_SIZE: u32 = 2560;

/// Lädt das Bild einer Datei gedreht: Bildschirmvorschau aus dem Cache, sonst JPG bzw.
/// eingebettetes JPEG der RAW-Datei (auf höchstens [`ANALYSIS_SIZE`] verkleinert).
pub fn load_image(path: &Path) -> Result<DynamicImage> {
    let (_, screen) = fotocore::preview::preview_paths(path);
    // (ausgeblendete Aufnahmen haben keine Cache-Vorschau – dann direkt aus der Datei)
    let fresh = |p: &Path| -> bool {
        let m = |q: &Path| std::fs::metadata(q).and_then(|m| m.modified()).ok();
        matches!((m(p), m(path)), (Some(a), Some(b)) if a >= b)
    };
    if fresh(&screen)
        && let Ok(img) = image::open(&screen)
    {
        return Ok(img);
    }
    let img = fotocore::preview::decode_source(path)?.ok_or_else(|| anyhow!("Format nicht unterstützt"))?;
    Ok(if img.width().max(img.height()) > ANALYSIS_SIZE {
        img.thumbnail(ANALYSIS_SIZE, ANALYSIS_SIZE)
    } else {
        img
    })
}

/// Gesichtsausschnitt aus dem Cache; fehlt er (z. B. bei aus XMP eingelesenen Gesichtern),
/// wird er erzeugt und abgelegt – bei ausgeblendeten Aufnahmen nur im Speicher.
pub fn crop_image(path: &Path, bx: &FaceBox) -> Result<DynamicImage> {
    let p = faces::crop_path(path, bx);
    if p.is_file()
        && let Ok(img) = image::open(&p)
    {
        return Ok(img);
    }
    let img = load_image(path)?;
    Ok(faces::write_crop(&img, path, bx)?.0)
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    /// Was gerade passiert (für die Anzeige)
    pub stage: String,
    pub done: usize,
    pub total: usize,
    /// Neu gefundene Gesichter
    pub faces: usize,
    /// Aus Sidecars übernommene Namen
    pub imported: usize,
    /// Übersprungene (unveränderte) Aufnahmen
    pub skipped: usize,
    pub errors: usize,
    /// „GPU (DirectML)“ / „CPU“
    pub device: String,
    /// Bilder je Sekunde
    pub rate: f32,
    /// Summe der Rechenzeit für Erkennung + Merkmale (Sekunden)
    pub infer_secs: f32,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

pub struct ScanJob {
    pub scope: Scope,
    pub progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

impl ScanJob {
    /// Startet einen Scan in eigenen Threads. `notify` wird bei Fortschritt aufgerufen.
    pub fn start(scope: Scope, lib_path: PathBuf, notify: impl Fn() + Send + Sync + 'static) -> ScanJob {
        let progress = Arc::new(Mutex::new(Progress { stage: tk!("Start …").into(), ..Default::default() }));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c, s) = (progress.clone(), cancel.clone(), scope.clone());
        let notify = Arc::new(notify);
        std::thread::Builder::new()
            .name("faces-scan".into())
            .spawn(move || {
                let n2 = notify.clone();
                let res = run(&s, &lib_path, &p, &c, &move || n2());
                let mut g = p.lock().unwrap();
                g.finished = true;
                g.cancelled = c.load(Ordering::Relaxed);
                match res {
                    Ok(()) => g.stage = if g.cancelled { tk!("Abgebrochen").into() } else { tk!("Fertig").into() },
                    Err(e) => {
                        log::error!("Gesichter-Scan: {e:#}");
                        g.stage = tk!("Fehler").into();
                        g.error = Some(format!("{e:#}"));
                    }
                }
                drop(g);
                notify();
            })
            .expect("Scan-Thread");
        ScanJob { scope, progress, cancel }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Progress {
        self.progress.lock().unwrap().clone()
    }
}

fn set(p: &Mutex<Progress>, notify: &dyn Fn(), f: impl FnOnce(&mut Progress)) {
    f(&mut p.lock().unwrap());
    notify();
}

fn run(scope: &Scope, lib_path: &Path, p: &Mutex<Progress>, cancel: &AtomicBool, notify: &dyn Fn()) -> Result<()> {
    let stop = || cancel.load(Ordering::Relaxed);
    // 1. Modelle
    if !models::present() {
        let mut last = Instant::now();
        models::ensure(
            |name, got, total| {
                if last.elapsed().as_millis() > 150 || got == total {
                    last = Instant::now();
                    set(p, notify, |g| {
                        // schon übersetzt (Zahlen darin); `i18n::t` lässt den Text unverändert
                        g.stage = fotocore::tr!(
                            "Modell laden: {name} ({got} von {total} MB)",
                            name,
                            got = fotocore::i18n::decimal(got as f64 / 1e6, 1),
                            total = fotocore::i18n::decimal(total as f64 / 1e6, 1)
                        );
                        g.done = (got / 1024) as usize;
                        g.total = (total / 1024) as usize;
                    });
                }
            },
            stop,
        )?;
    }
    if stop() {
        return Ok(());
    }
    // 2. Aufnahmen im Umfang
    let lib = Library::open(lib_path)?;
    set(p, notify, |g| {
        g.stage = tk!("Aufnahmen ermitteln …").into();
        g.done = 0;
        g.total = 0;
    });
    let targets = faces::scan_targets(&lib, scope)?;
    // 3. Namen aus Sidecars (Lightroom, digiKam …)
    set(p, notify, |g| {
        g.stage = tk!("Gesichtsregionen aus Sidecars lesen …").into();
        g.total = targets.len();
    });
    for (i, t) in targets.iter().enumerate() {
        if stop() {
            return Ok(());
        }
        let gf = GroupFiles { folder: t.folder.clone(), stem: t.stem.clone(), exts: t.exts.clone(), rep: Some(t.path.clone()) };
        match xmp_faces::import_group(&lib, &gf, false) {
            Ok(n) => p.lock().unwrap().imported += n,
            Err(e) => log::warn!("{}: {e:#}", t.path.display()),
        }
        if i % 200 == 0 {
            set(p, notify, |g| g.done = i);
        }
    }
    // 4. Neue/geänderte Aufnahmen
    let scanned = faces::scanned_map(&lib)?;
    let todo: VecDeque<Target> = targets.iter().filter(|t| faces::needs_scan(&scanned, t, MODEL_ID)).cloned().collect();
    let skipped = targets.len() - todo.len();
    set(p, notify, |g| {
        g.skipped = skipped;
        g.done = 0;
        g.total = todo.len();
        g.stage = if todo.is_empty() { tk!("Nichts Neues").into() } else { tk!("Erkennung vorbereiten …").into() };
    });
    if !todo.is_empty() {
        let mut engine = Engine::load(true)?;
        let device = engine.device.clone();
        set(p, notify, |g| {
            g.device = device.clone();
            g.stage = fotocore::tr!("Gesichter suchen ({device})", device);
        });
        scan_targets(&lib, todo, &mut engine, p, cancel, notify)?;
    }
    if stop() {
        return Ok(());
    }
    // 5. Vorschläge
    set(p, notify, |g| g.stage = tk!("Vorschläge berechnen …").into());
    faces::refresh_suggestions(&lib, &SuggestParams::default())?;
    Ok(())
}

fn scan_targets(lib: &Library, todo: VecDeque<Target>, engine: &mut Engine, p: &Mutex<Progress>, cancel: &AtomicBool, notify: &dyn Fn()) -> Result<()> {
    let queue = Arc::new(Mutex::new(todo));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<(Target, Result<DynamicImage>)>(6);
    let decoders = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 4) - 1;
    let mut handles = Vec::new();
    for i in 0..decoders.max(1) {
        let (q, s, tx) = (queue.clone(), stop.clone(), tx.clone());
        handles.push(
            std::thread::Builder::new()
                .name(format!("faces-decode-{i}"))
                .spawn(move || {
                    loop {
                        if s.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(t) = q.lock().unwrap().pop_front() else { break };
                        let img = load_image(&t.path);
                        if tx.send((t, img)).is_err() {
                            break;
                        }
                    }
                })
                .expect("Decoder-Thread"),
        );
    }
    drop(tx);
    let started = Instant::now();
    let mut done = 0usize;
    let mut since_refresh = 0usize;
    let mut series_dirty: Vec<String> = Vec::new();
    let result = (|| -> Result<()> {
        for (t, img) in rx.iter() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let t0 = Instant::now();
            let found = match img.and_then(|img| analyze(engine, &t, img)) {
                Ok(f) => f,
                Err(e) => {
                    log::warn!("{}: {e:#}", t.path.display());
                    p.lock().unwrap().errors += 1;
                    Vec::new()
                }
            };
            let n = found.len();
            faces::store_scan(lib, &t, MODEL_ID, &found)?;
            // Kopfdrehung neu: Serien dieses Ordners später neu einordnen
            if found.iter().any(|d| d.yaw.is_some()) && !series_dirty.iter().any(|f: &String| f.eq_ignore_ascii_case(&t.folder.to_string_lossy())) {
                series_dirty.push(t.folder.to_string_lossy().to_string());
            }
            done += 1;
            since_refresh += 1;
            let rate = done as f32 / started.elapsed().as_secs_f32().max(0.001);
            set(p, notify, |g| {
                g.done = done;
                g.faces += n;
                g.rate = rate;
                g.infer_secs += t0.elapsed().as_secs_f32();
            });
            if since_refresh >= 300 {
                since_refresh = 0;
                faces::refresh_suggestions(lib, &SuggestParams::default())?;
            }
        }
        Ok(())
    })();
    stop.store(true, Ordering::Relaxed);
    drop(rx);
    for h in handles {
        let _ = h.join();
    }
    // Serien-Rangfolge berücksichtigt die Kopfdrehung (einmal je Ordner)
    for f in series_dirty {
        crate::landmarks::update_series(lib, Some(f));
    }
    log::info!("Gesichter-Scan: {done} Aufnahmen in {:.1} s ({})", started.elapsed().as_secs_f32(), engine.device);
    result
}

/// Findet Gesichter, berechnet Merkmalsvektoren und legt die Ausschnitte ab.
pub fn analyze(engine: &mut Engine, t: &Target, img: DynamicImage) -> Result<Vec<Detected>> {
    let img = DynamicImage::ImageRgb8(img.into_rgb8());
    let rgb = img.as_rgb8().expect("RGB");
    let (w, h) = (rgb.width() as f32, rgb.height() as f32);
    let mut out = Vec::new();
    for f in engine.detect(rgb)? {
        let embedding = match engine.embed(rgb, &f) {
            Ok(e) => e,
            Err(e) => {
                log::warn!("{}: Merkmale: {e:#}", t.path.display());
                Vec::new()
            }
        };
        let bx = FaceBox { x: f.x / w, y: f.y / h, w: f.w / w, h: f.h / h }.clamped();
        let sharpness = match faces::write_crop(&img, &t.path, &bx) {
            Ok((_, s)) => Some(s),
            Err(e) => {
                log::warn!("{}: Ausschnitt: {e:#}", t.path.display());
                None
            }
        };
        let (landmarks, yaw) = pose(&f, w, h);
        out.push(Detected { bx, score: f.score, embedding, sharpness, landmarks, yaw });
    }
    Ok(out)
}

/// Merkmalspunkte normiert auf `w`×`h` und Kopfdrehung (aus den Pixelkoordinaten, damit das
/// Seitenverhältnis des Bildes die Schätzung nicht verzerrt).
pub fn pose(f: &RawFace, w: f32, h: f32) -> (Option<faces::Landmarks>, Option<f32>) {
    let lm = f.kps.map(|(x, y)| (x / w, y / h));
    (Some(lm), faces::estimate_yaw(&f.kps))
}

/// Nur Rahmen, Merkmalspunkte und Kopfdrehung (ohne Merkmalsvektoren und Ausschnitte) –
/// für das Nachtragen bei schon untersuchten Dateien ([`crate::landmarks`]).
pub fn detect_pose(engine: &mut Engine, img: DynamicImage) -> Result<Vec<Detected>> {
    let rgb = img.into_rgb8();
    let (w, h) = (rgb.width() as f32, rgb.height() as f32);
    Ok(engine
        .detect(&rgb)?
        .into_iter()
        .map(|f| {
            let (landmarks, yaw) = pose(&f, w, h);
            let bx = FaceBox { x: f.x / w, y: f.y / h, w: f.w / w, h: f.h / h }.clamped();
            Detected { bx, score: f.score, landmarks, yaw, ..Default::default() }
        })
        .collect())
}
