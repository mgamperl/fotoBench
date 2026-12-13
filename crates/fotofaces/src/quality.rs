//! KI-Bewertung der Bildqualität (Gesamteindruck) und der Schärfe mit SigLIP, im Hintergrund.
//!
//! **Modell**: SigLIP base/16, 224 px (Google, „Sigmoid Loss for Language Image
//! Pre-Training“), nur der Bildteil als ONNX (`models::SIGLIP_VISION`, 372 MB, beim ersten
//! Gebrauch geladen). Bewertet wird nach dem CLIP-IQA-Verfahren (Wang et al. 2023): Vergleich
//! des Bildvektors mit Textvektoren von Gegensatzpaaren, Softmax über das Paar (Temperatur
//! [`TEMP`]). Die Textvektoren sind einmalig mit dem Textteil desselben Modells berechnet und
//! liegen als `quality_text.bin` bei (4 Paare × 2 × 768 f32, little-endian; erzeugt mit
//! `tools/quality_text.py`):
//! Qualität „a good photo.“/„a bad photo.“, „a high quality photo.“/„a low quality photo.“;
//! Schärfe „a sharp photo.“/„a blurry photo.“, „a photo in sharp focus.“/„an out of focus photo.“.
//!
//! **Szene** aus demselben Bildvektor des ganzen Bilds (kein zusätzlicher Durchlauf): Kosinus zu
//! je einem Textvektor pro Klasse aus `fotocore::quality_ai::SCENES` (`scene_text.bin`,
//! Klassen × 768 f32, little-endian, je Klasse Mittel mehrerer Prompts, erzeugt mit
//! `tools/scene_text.py`), Softmax mit der Logit-Scale des Modells
//! (`quality_ai::scene_softmax`). Den Bildvektor selbst legt `quality_ai` als f16 ab (spätere
//! freie Textsuche).
//!
//! **Lizenz** (geprüft Dezember 2026): Die Gewichte `google/siglip-base-patch16-224` stehen
//! unter **Apache-2.0** (Hugging Face, Herkunft big_vision), ohne Einschränkungen der Nutzung
//! in der Modellkarte. Die ONNX-Fassung `Xenova/siglip-base-patch16-224` ist eine reine
//! Formatwandlung derselben Gewichte. Damit sind Nutzung und Weitergabe in einer Desktop-App
//! erlaubt (Lizenzhinweis in der Hilfe). Verworfen: OpenAI-CLIP und LAION-OpenCLIP (Modellkarten
//! erklären jeden „deployed use“ für außerhalb des Zwecks), TOPIQ/MUSIQ-Gewichte aus pyiqa
//! (CC BY-NC-SA bzw. S-Lab-Lizenz, nur nichtkommerziell), CLIP-IQA+ (S-Lab-Lizenz).
//! Die CLIP-IQA-Methode selbst ist frei umsetzbar; übernommen sind nur die Prompts.
//!
//! **Ablauf je Foto** ([`QualityEngine::assess`]): Bild aus dem Vorschau-Cache (sonst aus
//! der Datei), auf 896 px lange Kante; daraus das ganze Bild auf 224×224 (Qualität, Szene, Vektor) und fünf
//! 224er-Ausschnitte (Mitte, vier Viertel; Schärfe, Mittel der zwei schärfsten). Ein Durchlauf
//! mit 6 Bildern; CPU etwa 0,5 s, mit DirectML deutlich weniger.
//!
//! **Hintergrund** ([`spawn_background`]): niedrige Priorität, Sperre `quality-ai.lock`,
//! pausiert während eines Backups und wenn ausgeschaltet; Ergebnisse in `fotocore::quality_ai`.
//! Ist alles berechnet, wird das Modell aus dem Speicher genommen. Zur Neuberechnung vorgemerkte
//! Aufnahmen (`fotocore::quality_redo`) kommen zuerst; [`Shared::wake`] stößt die Berechnung
//! sofort an (lädt das Modell bei Bedarf wieder).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use fotocore::library::Library;
use fotocore::quality_ai;
use fotocore::tk;
use image::DynamicImage;
use image::imageops::FilterType;
use ort::session::Session;
use ort::value::Tensor;

use crate::engine::{oe, session};
use crate::models;

/// Kennung von Modell + Verfahren (Spalte `quality_ai.model`). Ändern = alles neu berechnen.
/// `+scene-v1`: Szene und Bildvektor kamen dazu (Dezember 2026), daher einmal alles neu.
pub const MODEL_ID: &str = "siglip-b16-224+clipiqa-v1+scene-v1";
/// Eingabegröße des Modells.
pub const SIZE: usize = 224;
/// Lange Kante, auf der die Schärfe-Ausschnitte genommen werden.
pub const TILE_BASE: u32 = 896;
/// Temperatur der Softmax über ein Gegensatzpaar (wie CLIP-IQA).
pub const TEMP: f32 = 100.0;
const DIM: usize = 768;

/// Textvektoren: [Paar][positiv, negativ][768]; Paare 0–1 Qualität, 2–3 Schärfe.
fn text() -> &'static Vec<[Vec<f32>; 2]> {
    static T: OnceLock<Vec<[Vec<f32>; 2]>> = OnceLock::new();
    T.get_or_init(|| {
        let raw = include_bytes!("quality_text.bin");
        let f: Vec<f32> = raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        (0..4).map(|p| [f[(2 * p) * DIM..(2 * p + 1) * DIM].to_vec(), f[(2 * p + 1) * DIM..(2 * p + 2) * DIM].to_vec()]).collect()
    })
}

/// Textvektoren der Szenen in Reihenfolge von `quality_ai::SCENES`.
fn scene_text() -> &'static Vec<Vec<f32>> {
    static T: OnceLock<Vec<Vec<f32>>> = OnceLock::new();
    T.get_or_init(|| {
        let raw = include_bytes!("scene_text.bin");
        let f: Vec<f32> = raw.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        f.chunks_exact(DIM).map(<[f32]>::to_vec).collect()
    })
}

/// Szenen-Anteile (Summe 1) für einen normierten Bildvektor.
pub fn scene_probs(img: &[f32]) -> Vec<f32> {
    let cos: Vec<f32> = scene_text().iter().map(|t| dot(img, t)).collect();
    quality_ai::scene_softmax(&cos)
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Anteil des positiven Texts eines Paars (0–1) für einen normierten Bildvektor.
pub fn antonym_prob(img: &[f32], pos: &[f32], neg: &[f32]) -> f32 {
    let (a, b) = (TEMP * dot(img, pos), TEMP * dot(img, neg));
    let m = a.max(b);
    let (ea, eb) = ((a - m).exp(), (b - m).exp());
    ea / (ea + eb)
}

/// Mittel über die Paare `pairs` (Indizes in [`text`]).
fn prob(img: &[f32], pairs: std::ops::Range<usize>) -> f32 {
    let t = text();
    let n = pairs.len() as f32;
    pairs.map(|i| antonym_prob(img, &t[i][0], &t[i][1])).sum::<f32>() / n
}

/// Mittel der zwei größten Werte (scharfes Motiv vor unscharfem Hintergrund zählt als scharf).
pub fn top2_mean(v: &[f32]) -> f32 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| b.total_cmp(a));
    match s.len() {
        0 => 0.0,
        1 => s[0],
        _ => (s[0] + s[1]) / 2.0,
    }
}

/// Bild → Eingabe 3×224×224, Werte (x/255 − 0,5)/0,5 (SigLIP-Vorverarbeitung).
fn push_input(out: &mut Vec<f32>, img: &image::RgbImage) {
    debug_assert_eq!((img.width() as usize, img.height() as usize), (SIZE, SIZE));
    let n = SIZE * SIZE;
    let start = out.len();
    out.resize(start + 3 * n, 0.0);
    for (x, y, p) in img.enumerate_pixels() {
        let i = y as usize * SIZE + x as usize;
        for c in 0..3 {
            out[start + c * n + i] = p.0[c] as f32 / 127.5 - 1.0;
        }
    }
}

/// Mittelpunkte (relativ) der Schärfe-Ausschnitte.
const TILES: [(f32, f32); 5] = [(0.5, 0.5), (0.3, 0.3), (0.7, 0.3), (0.3, 0.7), (0.7, 0.7)];

/// Die sechs Modelleingaben eines Fotos: ganzes Bild, dann die Ausschnitte.
pub fn inputs(img: &DynamicImage) -> Vec<f32> {
    let (w, h) = (img.width().max(1) as f32, img.height().max(1) as f32);
    let s = TILE_BASE as f32 / w.max(h);
    let (bw, bh) = (((w * s).round() as u32).max(SIZE as u32), ((h * s).round() as u32).max(SIZE as u32));
    let base = img.resize_exact(bw, bh, FilterType::Triangle).to_rgb8();
    let mut out = Vec::with_capacity(6 * 3 * SIZE * SIZE);
    push_input(&mut out, &image::imageops::resize(&base, SIZE as u32, SIZE as u32, FilterType::CatmullRom));
    let half = SIZE as f32 / 2.0;
    for (cx, cy) in TILES {
        let x = ((bw as f32 * cx - half).round().max(0.0) as u32).min(bw - SIZE as u32);
        let y = ((bh as f32 * cy - half).round().max(0.0) as u32).min(bh - SIZE as u32);
        push_input(&mut out, &image::imageops::crop_imm(&base, x, y, SIZE as u32, SIZE as u32).to_image());
    }
    out
}

pub struct QualityEngine {
    sess: Session,
    /// „GPU (DirectML)“ oder „CPU“
    pub device: String,
}

impl QualityEngine {
    /// Lädt das Modell (muss vorhanden sein, siehe [`models::ensure_all`]).
    pub fn load(prefer_gpu: bool) -> Result<QualityEngine> {
        let p = models::path_of(&models::SIGLIP_VISION);
        let want_gpu = prefer_gpu && std::env::var_os("FOTOFACES_CPU").is_none() && cfg!(windows);
        if want_gpu {
            match session(&p, true) {
                Ok(sess) => return Ok(QualityEngine { sess, device: "GPU (DirectML)".into() }),
                Err(e) => log::warn!("KI-Bewertung: DirectML nicht verfügbar, nutze CPU: {e:#}"),
            }
        }
        Ok(QualityEngine { sess: session(&p, false)?, device: "CPU".into() })
    }

    /// Normierte Bildvektoren für `n` Eingaben (aus [`inputs`]).
    fn embed(&mut self, data: Vec<f32>, n: usize) -> Result<Vec<Vec<f32>>> {
        let input = Tensor::from_array(([n, 3, SIZE, SIZE], data)).map_err(oe)?;
        let out = self.sess.run(ort::inputs!["pixel_values" => input]).map_err(oe)?;
        let (_, v) = out["pooler_output"].try_extract_tensor::<f32>().map_err(oe)?;
        if v.len() != n * DIM {
            bail!("unerwartete Ausgabe ({} Werte)", v.len());
        }
        Ok(v.chunks_exact(DIM)
            .map(|c| {
                let mut c = c.to_vec();
                fotocore::faces::normalize(&mut c);
                c
            })
            .collect())
    }

    /// Ein Durchlauf: Rohwerte Qualität und Schärfe, Szene und Bildvektor.
    pub fn assess(&mut self, img: &DynamicImage) -> Result<Assessment> {
        let data = inputs(img);
        let mut e = self.embed(data, 1 + TILES.len())?;
        let quality = prob(&e[0], 0..2);
        let tiles: Vec<f32> = e[1..].iter().map(|v| prob(v, 2..4)).collect();
        let scene = scene_probs(&e[0]);
        Ok(Assessment { quality, sharp: top2_mean(&tiles), scene, embedding: e.swap_remove(0) })
    }
}

/// Ergebnis von [`QualityEngine::assess`].
#[derive(Debug, Clone)]
pub struct Assessment {
    /// Rohwert KI-Qualität 0–1
    pub quality: f32,
    /// Rohwert KI-Schärfe 0–1
    pub sharp: f32,
    /// Szenen-Anteile in Reihenfolge von `quality_ai::SCENES`
    pub scene: Vec<f32>,
    /// Normierter Bildvektor des ganzen Bilds (768 Werte)
    pub embedding: Vec<f32>,
}

impl Assessment {
    pub fn computed(&self) -> quality_ai::Computed<'_> {
        quality_ai::Computed { quality_raw: self.quality, sharp_raw: self.sharp, scene: &self.scene, embedding: &self.embedding }
    }
}

/// Fortschritt der Hintergrundberechnung (für Statusleiste und MCP).
#[derive(Debug, Clone, Default)]
pub struct Progress {
    /// Rechnet gerade (sonst fertig, pausiert oder aus)
    pub running: bool,
    /// Was gerade passiert („Modell laden 40 %“, „Bewerten“ …)
    pub stage: String,
    /// Fotos mit aktuellem KI-Wert / insgesamt
    pub done: usize,
    pub total: usize,
    /// „GPU (DirectML)“ / „CPU“
    pub device: String,
    /// Sekunden je Foto (gleitender Mittelwert)
    pub secs_per_photo: f32,
    /// Davon zur Neuberechnung vorgemerkt und noch offen (`fotocore::quality_redo`)
    pub queued: usize,
    pub errors: usize,
    pub error: Option<String>,
}

/// Gemeinsamer Zustand zwischen Oberfläche und Hintergrund-Thread.
#[derive(Default)]
pub struct Shared {
    /// Eingeschaltet (Einstellung „KI-Bewertung“)
    pub enabled: AtomicBool,
    pub progress: Mutex<Progress>,
    /// Sofort weiterrechnen (nach „neu berechnen“), auch nach einem Ladefehler des Modells
    wake: AtomicBool,
}

impl Shared {
    /// Hintergrundberechnung anstoßen: nicht bis zu einer Minute warten, ein entladenes Modell
    /// wieder laden, fehlgeschlagene Dateien erneut versuchen.
    pub fn wake(&self) {
        self.wake.store(true, Ordering::SeqCst);
    }

    /// Schläft `d`, wacht bei [`Shared::wake`] früher auf. Gibt `true` zurück, wenn geweckt.
    fn sleep_or_wake(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        loop {
            if self.wake.swap(false, Ordering::SeqCst) {
                return true;
            }
            let now = Instant::now();
            if now >= end {
                return false;
            }
            std::thread::sleep((end - now).min(Duration::from_millis(250)));
        }
    }

    pub fn progress(&self) -> Progress {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }
    fn set(&self, f: impl FnOnce(&mut Progress)) {
        if let Ok(mut p) = self.progress.lock() {
            f(&mut p);
        }
    }
}

/// Startet die Berechnung auf einem eigenen Thread mit niedriger Priorität. `pause`: solange
/// `true`, wird nicht gerechnet (z. B. während eines Backups).
pub fn spawn_background(shared: Arc<Shared>, pause: impl Fn() -> bool + Send + 'static) {
    let _ = std::thread::Builder::new().name("quality-ai".into()).spawn(move || {
        fotocore::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(Duration::from_secs(15));
        let mut runner = Runner::default();
        loop {
            let wait = if shared.enabled.load(Ordering::Relaxed) && !pause() {
                match fotocore::quality_ai::try_lock_background() {
                    Some(_lock) => runner.step(&shared, &pause),
                    None => Duration::from_secs(60),
                }
            } else {
                runner.engine = None;
                shared.set(|p| p.running = false);
                Duration::from_secs(5)
            };
            if shared.sleep_or_wake(wait) {
                runner.failed.clear();
                runner.blocked_until = None;
            }
        }
    });
}

#[derive(Default)]
struct Runner {
    lib: Option<Library>,
    engine: Option<QualityEngine>,
    failed: std::collections::HashSet<std::path::PathBuf>,
    /// Seit wann `failed` gesammelt wird (nach `os::FAILED_RETRY` erneut versuchen)
    failed_since: Option<Instant>,
    /// Ladefehler des Modells (nicht ständig neu versuchen)
    blocked_until: Option<Instant>,
    /// Nacktheits-Werte aus den gespeicherten Bildvektoren schon nachgerechnet (einmal je Start)
    nude_filled: bool,
}

impl Runner {
    /// Ein Schritt: bis zu 16 Fotos. Gibt die Wartezeit bis zum nächsten Schritt zurück.
    fn step(&mut self, sh: &Shared, pause: &dyn Fn() -> bool) -> Duration {
        if self.blocked_until.is_some_and(|t| Instant::now() < t) {
            return Duration::from_secs(30);
        }
        if self.lib.is_none() {
            match Library::open_default() {
                Ok(l) => self.lib = Some(l),
                Err(e) => {
                    log::warn!("KI-Bewertung: Library: {e:#}");
                    return Duration::from_secs(60);
                }
            }
        }
        let Some(lib) = &self.lib else { return Duration::from_secs(60) };
        if !self.nude_filled {
            // braucht das Modell nicht, nur die gespeicherten Vektoren (auch nach einem Update)
            match quality_ai::fill_nude(&lib.conn) {
                Ok(0) => {}
                Ok(n) => log::info!("KI-Nacktheit: {n} Aufnahmen aus gespeicherten Bildvektoren berechnet"),
                Err(e) => log::warn!("KI-Nacktheit nachrechnen: {e:#}"),
            }
            self.nude_filled = true;
        }
        if self.failed_since.is_none_or(|t| t.elapsed() > fotocore::os::FAILED_RETRY) {
            self.failed.clear();
            self.failed_since = Some(Instant::now());
        }
        let failed = &self.failed;
        let todo = match fotocore::os::fetch_skipping(16, |k| quality_ai::pending(&lib.conn, MODEL_ID, k), |t| failed.contains(&t.2)) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("KI-Bewertung: {e:#}");
                return Duration::from_secs(60);
            }
        };
        if let Ok((d, t)) = quality_ai::counts(&lib.conn, MODEL_ID) {
            let q = fotocore::quality_redo::open_counts(&lib.conn).map(|c| c.1).unwrap_or(0);
            sh.set(|p| {
                p.done = d;
                p.total = t;
                p.queued = q;
            });
        }
        if todo.is_empty() {
            if self.engine.take().is_some() {
                log::info!("KI-Bewertung: alles berechnet, Modell entladen");
            }
            sh.set(|p| {
                p.running = false;
                p.stage = tk!("fertig").into();
            });
            return Duration::from_secs(60);
        }
        if self.engine.is_none() {
            sh.set(|p| {
                p.running = true;
                p.stage = tk!("Modell laden").into();
            });
            let r = (|| -> Result<QualityEngine> {
                models::ensure_all(
                    &models::QUALITY,
                    |_, got, all| sh.set(|p| p.stage = fotocore::tr!("Modell laden {pct} %", pct = got * 100 / all.max(1))),
                    || !sh.enabled.load(Ordering::Relaxed),
                )?;
                QualityEngine::load(true)
            })();
            match r {
                Ok(e) => {
                    log::info!("KI-Bewertung: Modell geladen ({})", e.device);
                    sh.set(|p| {
                        p.device = e.device.clone();
                        p.error = None;
                    });
                    self.engine = Some(e);
                }
                Err(e) => {
                    log::warn!("KI-Bewertung: Modell: {e:#}");
                    sh.set(|p| {
                        p.running = false;
                        p.error = Some(format!("{e:#}"));
                    });
                    self.blocked_until = Some(Instant::now() + Duration::from_secs(600));
                    return Duration::from_secs(30);
                }
            }
        }
        let Some(engine) = &mut self.engine else { return Duration::from_secs(60) };
        sh.set(|p| {
            p.running = true;
            // bleibt deutsch: fotoLib vergleicht darauf und übersetzt erst die Anzeige
            p.stage = tk!("Bewerten").into();
        });
        for (folder, stem, path, mtime) in todo {
            if !sh.enabled.load(Ordering::Relaxed) || pause() {
                break;
            }
            let redo = fotocore::quality_redo::Part::Ai;
            // Nicht erreichbar (Laufwerk getrennt …): still übergehen, nicht als Fehler zählen;
            // eine Vormerkung nicht ewig offen lassen (die normale Berechnung holt es nach)
            if !path.is_file() {
                let _ = fotocore::quality_redo::clear(&lib.conn, &folder, &stem, redo);
                self.failed.insert(path);
                continue;
            }
            let t0 = Instant::now();
            let r = (|| -> Result<()> {
                let img = crate::scan::load_image(&path).context("Bild laden")?;
                let a = engine.assess(&img)?;
                quality_ai::store_full(&lib.conn, &folder, &stem, &path.to_string_lossy(), mtime, MODEL_ID, &a.computed())?;
                Ok(())
            })();
            match r {
                Ok(()) => {
                    let dt = t0.elapsed().as_secs_f32();
                    sh.set(|p| {
                        p.done += 1;
                        p.queued = p.queued.saturating_sub(1);
                        p.secs_per_photo = if p.secs_per_photo == 0.0 { dt } else { 0.9 * p.secs_per_photo + 0.1 * dt };
                    });
                }
                Err(e) => {
                    log::warn!("KI-Bewertung {}: {e:#}", path.display());
                    let _ = fotocore::quality_redo::clear(&lib.conn, &folder, &stem, redo);
                    self.failed.insert(path);
                    sh.set(|p| p.errors += 1);
                }
            }
        }
        Duration::from_millis(100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_vectors_normalized() {
        let t = text();
        assert_eq!(t.len(), 4);
        for pair in t {
            for v in pair {
                let n = dot(v, v).sqrt();
                assert!((n - 1.0).abs() < 1e-3, "Norm {n}");
            }
        }
    }

    #[test]
    fn scene_vectors_match_classes() {
        let t = scene_text();
        assert_eq!(t.len(), quality_ai::SCENES.len());
        assert_eq!(include_bytes!("scene_text.bin").len(), quality_ai::SCENES.len() * DIM * 4);
        for v in t {
            assert!((dot(v, v).sqrt() - 1.0).abs() < 1e-3);
        }
        // Bildvektor = Textvektor einer Klasse → diese Klasse gewinnt
        let p = scene_probs(&t[4]);
        assert_eq!(quality_ai::best_scene(&p).map(|b| b.0), Some(4));
        assert!((p.iter().sum::<f32>() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn antonym_and_top2() {
        let pos = [1.0, 0.0];
        let neg = [0.0, 1.0];
        assert!((antonym_prob(&[0.7071, 0.7071], &pos, &neg) - 0.5).abs() < 1e-4);
        assert!(antonym_prob(&[0.2, 0.1], &pos, &neg) > 0.99);
        assert!((top2_mean(&[0.1, 0.9, 0.5, 0.7]) - 0.8).abs() < 1e-6);
        assert_eq!(top2_mean(&[0.3]), 0.3);
    }

    #[test]
    fn inputs_shape_and_range() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(1200, 800, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 255])));
        let v = inputs(&img);
        assert_eq!(v.len(), 6 * 3 * SIZE * SIZE);
        assert!(v.iter().all(|x| (-1.0..=1.0).contains(x)));
        // sehr kleines Bild
        let tiny = DynamicImage::ImageRgb8(image::RgbImage::new(50, 30));
        assert_eq!(inputs(&tiny).len(), 6 * 3 * SIZE * SIZE);
    }

    /// Mit echtem Modell (`FOTOFACES_MODELS` oder `%APPDATA%\fotoSync\models`) und Testbildern
    /// in `FOTOFACES_QUALITY_IMAGES`: das Original ist schärfer als künstlich weichgezeichnete Fassungen.
    /// `cargo test -p fotofaces quality::tests::real_model -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_model() {
        let dir = std::env::var_os("FOTOFACES_QUALITY_IMAGES").expect("FOTOFACES_QUALITY_IMAGES");
        let mut eng = QualityEngine::load(std::env::var_os("QUALITY_GPU").is_some()).unwrap();
        println!("Gerät: {}", eng.device);
        let mut wins = 0;
        let mut n = 0;
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")) {
                continue;
            }
            let img = crate::scan::load_image(&p).unwrap();
            let t0 = Instant::now();
            let a0 = eng.assess(&img).unwrap();
            let dt = t0.elapsed().as_secs_f32();
            let (q0, s0) = (a0.quality, a0.sharp);
            let a2 = eng.assess(&img.blur(2.0)).unwrap();
            let a5 = eng.assess(&img.blur(5.0)).unwrap();
            let (q2, s2, q5, s5) = (a2.quality, a2.sharp, a5.quality, a5.sharp);
            let norm = |s| quality_ai::normalize(s, quality_ai::SHARP_RANGE);
            println!(
                "{}: Q {q0:.2}/{q2:.2}/{q5:.2}  Schärfe roh {s0:.2}/{s2:.2}/{s5:.2} normiert {:.2}/{:.2}/{:.2}  {dt:.2} s",
                p.file_name().unwrap().to_string_lossy(),
                norm(s0),
                norm(s2),
                norm(s5)
            );
            n += 1;
            // nahe 0 ist die Reihenfolge leicht/stark unscharf zufällig; das Original muss vorn liegen
            if s0 > s2 && s0 > s5 {
                wins += 1;
            }
        }
        println!("scharf vor unscharf: {wins} von {n}");
        assert!(n > 0 && wins * 10 >= n * 9);
    }

    /// Szenen an echten Bildern ausgeben (wie `real_model`, Bilder in `FOTOFACES_QUALITY_IMAGES`).
    /// `cargo test -p fotofaces quality::tests::real_scenes -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_scenes() {
        let dir = std::env::var_os("FOTOFACES_QUALITY_IMAGES").expect("FOTOFACES_QUALITY_IMAGES");
        let mut eng = QualityEngine::load(false).unwrap();
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        for p in files {
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg") || x.eq_ignore_ascii_case("png")) {
                continue;
            }
            let a = eng.assess(&crate::scan::load_image(&p).unwrap()).unwrap();
            let mut o: Vec<usize> = (0..a.scene.len()).collect();
            o.sort_by(|x, y| a.scene[*y].total_cmp(&a.scene[*x]));
            let top: Vec<String> = o.iter().take(3).map(|&i| format!("{} {:.0} %", quality_ai::SCENES[i].1, a.scene[i] * 100.0)).collect();
            println!("{}: {}", p.file_name().unwrap().to_string_lossy(), top.join(", "));
            assert_eq!(a.embedding.len(), DIM);
        }
    }
}
