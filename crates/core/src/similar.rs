//! Fingerabdruck des Bildinhalts, um neu gespeicherte Fassungen desselben Fotos zu finden
//! (gedreht, mit anderen Metadaten oder neu komprimiert – byte-verschieden, aber dasselbe Bild).
//!
//! Ablauf: Das Bild wird klein geladen – aus der Miniatur im Vorschau-Cache, sonst direkt aus
//! dem JPEG mit Skalierung beim Dekodieren (1/8: nur die Gleichanteile der 8×8-Blöcke, viel
//! schneller als ganz dekodieren) –, nach EXIF gedreht und in Graustufen verkleinert. Daraus
//! entstehen zwei Kennungen:
//! * **pHash** (64 Bit, niedrige Frequenzen der DCT auf 32×32) – robust gegen Neukomprimieren,
//!   dient der schnellen Paarsuche,
//! * **Kleinbild** (16×16 Graustufen) – grobe Vorauswahl: Nach Angleichen der Helligkeit
//!   darf kein 2×2-Block mehr als [`MAX_BLOCK`] abweichen.
//!
//! Wer beides besteht (und das Seitenverhältnis teilt), ist nur **Kandidat**. Bestätigt wird
//! mit dem feineren Blockvergleich im 64er-Raster ([`fine_distance`], [`confirmed`]). Gemessen
//! an einer echten Library: Neu gespeicherte und verkleinerte Kopien (Messenger, Facebook)
//! liegen bei 0–3, Serienbilder ruhiger Motive ab etwa 2,2 – Serienbilder liegen aber im
//! selben Ordner, Kopien fast immer in einem anderen. Deshalb gilt im selben Ordner die
//! strengere Schwelle.
//!
//! Die Duplikatsuche ([`crate::dups`]) vergleicht so die ganze Library; die Kennungen liegen
//! in der Tabelle `image_prints`, die Feinprüfungen in `image_pairs` (Größe +
//! Änderungszeit als Schlüssel); die Kennungen werden im Hintergrund vorberechnet.

use std::io::Cursor;
use std::path::Path;

use anyhow::{Context, Result};
use image::{imageops::FilterType, DynamicImage, GrayImage};

/// Höchstens so viele abweichende Bits im pHash
pub const MAX_PHASH: u32 = 6;
/// Grobe Vorauswahl: größte mittlere Abweichung eines 2×2-Blocks im Kleinbild (Graustufen 0–255)
pub const MAX_BLOCK: f32 = 3.0;
/// Raster der Feinprüfung
pub const FINE: u32 = 64;
/// Feinprüfung, Dateien im selben Ordner (Serienbilder liegen ab etwa 2,2)
pub const MAX_FINE_SAME_FOLDER: f32 = 1.5;
/// Feinprüfung, Dateien in verschiedenen Ordnern (doppelt neu komprimierte Kopien bis etwa 3)
pub const MAX_FINE: f32 = 3.5;
/// Seitenlänge des Kleinbilds
pub const TINY: usize = 16;

/// Fingerabdruck eines Bildes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Print {
    pub phash: u64,
    /// Kleinbild 16×16 Graustufen, zeilenweise
    pub tiny: [u8; TINY * TINY],
    /// Seitenverhältnis Breite/Höhe × 1000 (nach dem Drehen)
    pub aspect: u32,
}

impl Print {
    /// Abstand im pHash (abweichende Bits)
    pub fn phash_distance(&self, o: &Print) -> u32 {
        (self.phash ^ o.phash).count_ones()
    }
    /// Größte mittlere Abweichung eines 2×2-Blocks im Kleinbild, nach Angleichen der Helligkeit
    pub fn block_distance(&self, o: &Print) -> f32 {
        let mean = |t: &[u8]| t.iter().map(|&x| x as f32).sum::<f32>() / t.len() as f32;
        let (ma, mb) = (mean(&self.tiny), mean(&o.tiny));
        let mut worst = 0f32;
        for by in 0..TINY / 2 {
            for bx in 0..TINY / 2 {
                let mut t = 0f32;
                for y in 0..2 {
                    for x in 0..2 {
                        let i = (by * 2 + y) * TINY + bx * 2 + x;
                        t += ((self.tiny[i] as f32 - ma) - (o.tiny[i] as f32 - mb)).abs();
                    }
                }
                worst = worst.max(t / 4.0);
            }
        }
        worst
    }
    /// Kandidat für dasselbe Bild (grobe Vorauswahl; bestätigt wird mit [`fine_distance`])
    pub fn same_image(&self, o: &Print) -> bool {
        let (a, b) = (self.aspect.max(1) as f32, o.aspect.max(1) as f32);
        self.phash_distance(o) <= MAX_PHASH && (a / b - 1.0).abs() < 0.03 && self.block_distance(o) <= MAX_BLOCK
    }
}

/// Größte mittlere Abweichung eines Blocks (Raster `n`×`n`, 8×8 Blöcke) zwischen zwei
/// Bildern nach Angleichen der Helligkeit – feinere Prüfung für Kandidatenpaare.
pub fn block_distance_at(a: &GrayImage, b: &GrayImage, n: u32) -> f32 {
    let fa = image::imageops::resize(a, n, n, FilterType::Triangle).into_raw();
    let fb = image::imageops::resize(b, n, n, FilterType::Triangle).into_raw();
    let mean = |t: &[u8]| t.iter().map(|&x| x as f32).sum::<f32>() / t.len() as f32;
    let (ma, mb) = (mean(&fa), mean(&fb));
    let bs = (n / 8).max(1) as usize;
    let n = n as usize;
    let mut worst = 0f32;
    for by in 0..n / bs {
        for bx in 0..n / bs {
            let mut t = 0f32;
            for y in 0..bs {
                for x in 0..bs {
                    let i = (by * bs + y) * n + bx * bs + x;
                    t += ((fa[i] as f32 - ma) - (fb[i] as f32 - mb)).abs();
                }
            }
            worst = worst.max(t / (bs * bs) as f32);
        }
    }
    worst
}

/// Feinprüfung zweier Dateien: Blockabweichung im 64er-Raster; `None`, wenn eine nicht lesbar ist.
pub fn fine_distance(a: &Path, b: &Path) -> Option<f32> {
    let ia = small_image(a).ok()??;
    let ib = small_image(b).ok()??;
    Some(block_distance_at(&ia, &ib, FINE))
}

/// Besteht ein Paar mit Feinabstand `fine` die Prüfung?
pub fn confirmed(fine: f32, same_folder: bool) -> bool {
    fine <= if same_folder { MAX_FINE_SAME_FOLDER } else { MAX_FINE }
}

/// Fingerabdruck einer Bilddatei; `None`, wenn das Format nicht lesbar ist.
pub fn compute(path: &Path) -> Result<Option<Print>> {
    let Some(img) = small_image(path)? else { return Ok(None) };
    Ok(Some(print_of(&img)))
}

/// Fingerabdruck eines (beliebig großen) Graustufenbildes.
pub fn print_of(img: &GrayImage) -> Print {
    let aspect = (img.width() as u64 * 1000 / img.height().max(1) as u64) as u32;
    // pHash: 32×32, DCT, 8×8 niedrigste Frequenzen gegen ihren Median
    let s = image::imageops::resize(img, 32, 32, FilterType::Triangle);
    let px: Vec<f32> = s.pixels().map(|p| p.0[0] as f32).collect();
    let cos: Vec<f32> = (0..8 * 32).map(|k| ((2 * (k % 32) + 1) as f32 * (k / 32) as f32 * std::f32::consts::PI / 64.0).cos()).collect();
    // erst Zeilen (32 Zeilen × 8 Frequenzen), dann Spalten (8 × 8)
    let mut rows = [0f32; 32 * 8];
    for y in 0..32 {
        for u in 0..8 {
            rows[y * 8 + u] = (0..32).map(|x| px[y * 32 + x] * cos[u * 32 + x]).sum();
        }
    }
    let mut coef = [0f32; 64];
    for v in 0..8 {
        for u in 0..8 {
            coef[v * 8 + u] = (0..32).map(|y| rows[y * 8 + u] * cos[v * 32 + y]).sum();
        }
    }
    let mut sorted: Vec<f32> = coef[1..].to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2];
    let mut phash = 0u64;
    for (i, c) in coef.iter().enumerate() {
        if *c > median {
            phash |= 1 << i;
        }
    }
    let small = image::imageops::resize(img, TINY as u32, TINY as u32, FilterType::Triangle);
    let mut tiny = [0u8; TINY * TINY];
    tiny.copy_from_slice(small.as_raw());
    Print { phash, tiny, aspect }
}

/// Pixelmaße aus dem Dateikopf (JPEG: nur bis zum Bildkopf gelesen, PNG: IHDR). Schnell, weil
/// nicht die ganze Datei gelesen wird.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    use std::io::{Read, Seek};
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut head = [0u8; 3];
    f.read_exact(&mut head).ok()?;
    f.rewind().ok()?;
    if head == [0xFF, 0xD8, 0xFF] {
        let mut dec = jpeg_decoder::Decoder::new(f);
        dec.read_info().ok()?;
        let i = dec.info()?;
        return Some((i.width as u32, i.height as u32));
    }
    image::ImageReader::new(f).with_guessed_format().ok()?.into_dimensions().ok()
}

/// Bild klein und gedreht laden: frische Miniatur aus dem Cache, sonst JPEG mit 1/8-Skalierung
/// (bzw. das eingebettete JPEG einer RAF), sonst PNG.
pub fn small_image(path: &Path) -> Result<Option<GrayImage>> {
    let (thumb, _) = crate::preview::preview_paths(path);
    let mtime = |q: &Path| std::fs::metadata(q).and_then(|m| m.modified()).ok();
    if let (Some(t), Some(f)) = (mtime(&thumb), mtime(path))
        && t >= f
        && let Ok(img) = image::open(&thumb)
    {
        return Ok(Some(img.to_luma8()));
    }
    if let Some(bytes) = crate::preview::source_jpeg(path)? {
        return decode_jpeg_small(&bytes).map(Some);
    }
    if crate::preview::is_png(path) {
        let img = image::open(path).with_context(|| format!("{} lesen", path.display()))?;
        return Ok(Some(img.thumbnail(256, 256).to_luma8()));
    }
    Ok(None)
}

/// JPEG mit Skalierung beim Dekodieren (mindestens 64 px an der kurzen Kante) und EXIF-Drehung.
fn decode_jpeg_small(bytes: &[u8]) -> Result<GrayImage> {
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    dec.read_info().context("JPEG-Kopf lesen")?;
    dec.scale(64, 64).context("JPEG skalieren")?;
    let data = dec.decode().context("JPEG dekodieren")?;
    let info = dec.info().context("JPEG ohne Kopf")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let gray: Vec<u8> = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => data,
        jpeg_decoder::PixelFormat::L16 => data.chunks_exact(2).map(|c| c[0]).collect(),
        jpeg_decoder::PixelFormat::RGB24 => data.chunks_exact(3).map(|c| luma(c[0], c[1], c[2])).collect(),
        jpeg_decoder::PixelFormat::CMYK32 => data
            .chunks_exact(4)
            .map(|c| {
                let k = 255 - c[3] as u16;
                let f = |x: u8| ((255 - x as u16) * k / 255) as u8;
                luma(f(c[0]), f(c[1]), f(c[2]))
            })
            .collect(),
    };
    let img = GrayImage::from_raw(w, h, gray).context("JPEG-Größe passt nicht")?;
    let mut img = DynamicImage::ImageLuma8(img);
    if let Some(o) = dec.exif_data().and_then(exif_orientation) {
        img.apply_orientation(o);
    }
    Ok(img.to_luma8())
}

fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000) as u8
}

/// Orientierung aus rohen EXIF-Daten (APP1 ohne „Exif\0\0“).
pub(crate) fn exif_orientation(raw: &[u8]) -> Option<image::metadata::Orientation> {
    let exif = exif::Reader::new().read_raw(raw.to_vec()).ok()?;
    let v = exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?.value.get_uint(0)?;
    image::metadata::Orientation::from_exif(v as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(w: u32, h: u32, shift: u32) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| image::Luma([(((x + shift) * 255 / w) ^ (y * 200 / h)) as u8]))
    }

    #[test]
    fn same_picture_matches_other_does_not() {
        let a = pattern(400, 300, 0);
        // neu komprimiert: andere Größe, leichtes Rauschen
        let mut b = image::imageops::resize(&a, 640, 480, FilterType::CatmullRom);
        for (i, p) in b.pixels_mut().enumerate() {
            p.0[0] = p.0[0].saturating_add((i % 3) as u8);
        }
        let c = pattern(400, 300, 90);
        let (pa, pb, pc) = (print_of(&a), print_of(&b), print_of(&c));
        assert!(pa.same_image(&pb), "{} {}", pa.phash_distance(&pb), pa.block_distance(&pb));
        assert!(!pa.same_image(&pc), "{} {}", pa.phash_distance(&pc), pa.block_distance(&pc));
        // kleine Bewegung (Serienbild): pHash fast gleich, ein Block weicht ab
        let mut d = a.clone();
        for y in 100..140 {
            for x in 150..190 {
                d.put_pixel(x, y, image::Luma([255]));
            }
        }
        assert!(!pa.same_image(&print_of(&d)), "{}", pa.block_distance(&print_of(&d)));
        // gedreht passt das Seitenverhältnis nicht
        let r = image::imageops::rotate90(&a);
        assert!(!pa.same_image(&print_of(&r)));
    }

    #[test]
    fn jpeg_is_decoded_small_and_rotated() {
        let dir = std::env::temp_dir().join(format!("fotosync-similar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.jpg");
        DynamicImage::ImageLuma8(pattern(1600, 1200, 0)).to_rgb8().save(&p).unwrap();
        let small = small_image(&p).unwrap().unwrap();
        assert!(small.width() < 400 && small.width() >= 64, "{}", small.width());
        let full = print_of(&pattern(1600, 1200, 0));
        assert!(compute(&p).unwrap().unwrap().same_image(&full));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
