//! Inferenz mit ONNX Runtime: YuNet findet Gesichter, SFace berechnet Merkmalsvektoren.
//! Auf Windows zuerst DirectML (GPU), sonst CPU. `FOTOFACES_CPU=1` erzwingt die CPU.

use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use image::RgbImage;
#[cfg(windows)]
use ort::ep;
use ort::session::Session;
use ort::value::Tensor;

use crate::align;
use crate::detect::{self, RawFace, StrideOut};
use crate::models;

/// Eingabegröße von YuNet 2023mar (fest).
pub const DET_SIZE: usize = 640;
/// Mindestsicherheit einer Erkennung.
pub const DET_THRESHOLD: f32 = 0.7;
/// Gesichter mit kürzerer Seite (in Pixeln des Analysebildes) werden verworfen.
pub const MIN_FACE_PX: f32 = 24.0;

static ENV: OnceLock<std::result::Result<ort::environment::Environment, String>> = OnceLock::new();

fn env() -> Result<&'static ort::environment::Environment> {
    ENV.get_or_init(|| ort::init().with_name("fotofaces").build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| anyhow!("ONNX Runtime: {e}"))
}

pub struct Engine {
    det: Session,
    rec: Session,
    /// „GPU (DirectML)“ oder „CPU“
    pub device: String,
}

pub(crate) fn oe<R>(e: ort::Error<R>) -> anyhow::Error {
    anyhow!("{e}")
}

pub(crate) fn session(path: &std::path::Path, gpu: bool) -> Result<Session> {
    let mut b = Session::builder(env()?)?;
    #[cfg(windows)]
    if gpu {
        // DirectML: keine Speichermuster, keine parallele Ausführung (Vorgabe von ONNX Runtime)
        b = b.with_memory_pattern(false).map_err(oe)?.with_parallel_execution(false).map_err(oe)?;
        b = b.with_execution_providers([ep::DirectML::default().build().error_on_failure()]).map_err(oe)?;
        return b.commit_from_file(path).with_context(|| format!("{} laden", path.display()));
    }
    // GPU nur über DirectML (Windows); sonst immer CPU
    let _ = gpu;
    {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
        b = b.with_intra_threads(threads).map_err(oe)?;
    }
    b.commit_from_file(path).with_context(|| format!("{} laden", path.display()))
}

impl Engine {
    /// Lädt beide Modelle (müssen vorhanden sein, siehe [`models::ensure`]).
    pub fn load(prefer_gpu: bool) -> Result<Engine> {
        let det_p = models::path_of(&models::YUNET);
        let rec_p = models::path_of(&models::SFACE);
        let want_gpu = prefer_gpu && std::env::var_os("FOTOFACES_CPU").is_none() && cfg!(windows);
        if want_gpu {
            match (session(&det_p, true), session(&rec_p, true)) {
                (Ok(det), Ok(rec)) => return Ok(Engine { det, rec, device: "GPU (DirectML)".into() }),
                (a, b) => {
                    let e = a.err().or(b.err()).map(|e| format!("{e:#}")).unwrap_or_default();
                    log::warn!("DirectML nicht verfügbar, nutze CPU: {e}");
                }
            }
        }
        Ok(Engine { det: session(&det_p, false)?, rec: session(&rec_p, false)?, device: "CPU".into() })
    }

    /// YuNet auf einem 640×640-Bild (RGB, links oben ausgerichtet, Rest schwarz).
    fn detect_square(&mut self, img: &RgbImage) -> Result<Vec<RawFace>> {
        let n = DET_SIZE * DET_SIZE;
        let mut data = vec![0f32; 3 * n];
        for (x, y, p) in img.enumerate_pixels() {
            let (x, y) = (x as usize, y as usize);
            if x >= DET_SIZE || y >= DET_SIZE {
                continue;
            }
            let i = y * DET_SIZE + x;
            // BGR, 0..255
            data[i] = p.0[2] as f32;
            data[n + i] = p.0[1] as f32;
            data[2 * n + i] = p.0[0] as f32;
        }
        let input = Tensor::from_array(([1usize, 3, DET_SIZE, DET_SIZE], data))?;
        let out = self.det.run(ort::inputs!["input" => input])?;
        let get = |name: &str| -> Result<&[f32]> { Ok(out[name].try_extract_tensor::<f32>()?.1) };
        let mut strides = Vec::new();
        for s in [8usize, 16, 32] {
            strides.push(StrideOut {
                stride: s,
                cls: get(&format!("cls_{s}"))?,
                obj: get(&format!("obj_{s}"))?,
                bbox: get(&format!("bbox_{s}"))?,
                kps: get(&format!("kps_{s}"))?,
            });
        }
        Ok(detect::decode(&strides, DET_SIZE, DET_THRESHOLD))
    }

    /// Findet Gesichter im ganzen Bild (Pixelkoordinaten von `img`): einmal verkleinert auf
    /// 640 px, bei großen Bildern zusätzlich in Kacheln auf 1280 px (kleine Gesichter).
    pub fn detect(&mut self, img: &RgbImage) -> Result<Vec<RawFace>> {
        let (w, h) = (img.width() as f32, img.height() as f32);
        let long = w.max(h);
        let mut all = Vec::new();
        // ganzes Bild
        let s1 = DET_SIZE as f32 / long;
        let small = image::imageops::thumbnail(img, ((w * s1).round() as u32).max(1), ((h * s1).round() as u32).max(1));
        all.extend(self.detect_square(&small)?.into_iter().map(|f| f.map((0.0, 0.0), s1)));
        // Kacheln
        if long >= 1600.0 {
            let s2 = 2.0 * DET_SIZE as f32 / long;
            let mid = image::imageops::thumbnail(img, ((w * s2).round() as u32).max(1), ((h * s2).round() as u32).max(1));
            for (tx, ty) in detect::tiles(mid.width() as usize, mid.height() as usize, DET_SIZE, 160) {
                let tw = (DET_SIZE as u32).min(mid.width() - tx as u32);
                let th = (DET_SIZE as u32).min(mid.height() - ty as u32);
                let tile = image::imageops::crop_imm(&mid, tx as u32, ty as u32, tw, th).to_image();
                let found = self.detect_square(&tile)?;
                // Gesichter am Kachelrand (abgeschnitten) überlassen wir den Nachbarkacheln
                let edge = 4.0;
                for f in found {
                    let cut = (f.x < edge && tx > 0)
                        || (f.y < edge && ty > 0)
                        || (f.x + f.w > tw as f32 - edge && (tx as u32 + tw) < mid.width())
                        || (f.y + f.h > th as f32 - edge && (ty as u32 + th) < mid.height());
                    if !cut {
                        all.push(f.map((tx as f32, ty as f32), s2));
                    }
                }
            }
        }
        let faces = detect::nms(all, 0.3);
        Ok(faces.into_iter().filter(|f| f.w.min(f.h) >= MIN_FACE_PX).collect())
    }

    /// Normierter 128-dim. Merkmalsvektor eines Gesichts (Pixelkoordinaten von `img`).
    pub fn embed(&mut self, img: &RgbImage, face: &RawFace) -> Result<Vec<f32>> {
        let crop = align::align(img, &face.kps).ok_or_else(|| anyhow!("Ausrichtung nicht möglich"))?;
        let n = (align::SIZE * align::SIZE) as usize;
        let mut data = vec![0f32; 3 * n];
        for (x, y, p) in crop.enumerate_pixels() {
            let i = y as usize * align::SIZE as usize + x as usize;
            // RGB, 0..255 (OpenCV: blobFromImage(swapRB = true))
            data[i] = p.0[0] as f32;
            data[n + i] = p.0[1] as f32;
            data[2 * n + i] = p.0[2] as f32;
        }
        let input = Tensor::from_array(([1usize, 3, align::SIZE as usize, align::SIZE as usize], data))?;
        let out = self.rec.run(ort::inputs![input])?;
        let mut v = out[0].try_extract_tensor::<f32>()?.1.to_vec();
        fotocore::faces::normalize(&mut v);
        Ok(v)
    }
}
