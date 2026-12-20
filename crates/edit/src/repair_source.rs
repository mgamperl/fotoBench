//! Grundlage des Reparaturfensters: eine Datei, ihre automatisch gefundenen Bruchstellen und
//! das Ergebnis für eine beliebige (von Hand geänderte) Liste von Bruchstellen.
//!
//! Bei Baseline-JPEGs, in deren Bilddaten sich Bruchstellen finden, wird verlustfrei in den
//! DCT-Daten gerechnet ([`crate::jpegfix`]); die Bruchstellen liegen dann im Raster der
//! 8×8-Blöcke und der Farbstich ist in Y/Cb/Cr angegeben. Sonst wird auf den Pixeln
//! gerechnet ([`crate::repair`]), Farbstich in R/G/B. [`Units`] rechnet zwischen Bildpixeln
//! und diesem Raster um.
//!
//! RAW-Dateien mit eingebettetem JPEG (z. B. NEF): Ist dieses JPEG beschädigt (das zeigen
//! Galerie und Betrachter), wird es verlustfrei repariert und als JPEG-Kopie gespeichert –
//! mit den EXIF-Daten der RAW-Datei. Die RAW-Daten selbst bleiben unangetastet.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use image::DynamicImage;
use image::metadata::Orientation;

use crate::jpegfix::Jpeg;
use crate::repair::Damage;

/// Raster, in dem die Bruchstellen einer [`Source`] angegeben sind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Units {
    /// Bildpixel je Rastereinheit (JPEG: 8, Pixel: 1)
    pub scale: u32,
    /// kleinster Schritt für Versatz und Bruchspalte (in Rastereinheiten)
    pub step: u32,
    /// Höhe einer Blockzeile (in Rastereinheiten)
    pub band: u32,
    /// Rastergröße (Breite, Höhe)
    pub size: (u32, u32),
    /// verlustfrei in den JPEG-Daten (Farbe dann Y/Cb/Cr statt R/G/B)
    pub lossless: bool,
    /// Das Foto steht laut EXIF anders, als die Bilddaten liegen (Hochformat): angezeigt
    /// wird hier trotzdem die gespeicherte Lage, damit die Bruchstellen waagrecht liegen.
    pub turned: bool,
}

impl Units {
    /// Bruchstelle am Bildpunkt `(x, y)` (Pixel), noch ohne Versatz und Farbstich.
    pub fn damage_at(&self, x: f32, y: f32) -> Damage {
        let s = self.scale as f32;
        let row = ((y / s) as u32 / self.band.max(1)) * self.band.max(1);
        let col = ((x / s) as u32 / self.step.max(1)) * self.step.max(1);
        Damage { row: row.min(self.size.1.saturating_sub(1)), col: col.min(self.size.0.saturating_sub(1)), shift: 0, band: self.band, offset: [0; 3] }
    }

    /// Farbunterschied (R, G, B; unten minus oben) in die Kanäle des Farbstichs umrechnen.
    pub fn color_delta(&self, rgb: [f32; 3]) -> [i32; 3] {
        let [r, g, b] = rgb;
        if self.lossless {
            [0.299 * r + 0.587 * g + 0.114 * b, -0.1687 * r - 0.3313 * g + 0.5 * b, 0.5 * r - 0.4187 * g - 0.0813 * b].map(|v| v.round() as i32)
        } else {
            rgb.map(|v| v.round() as i32)
        }
    }
}

enum Kind {
    Jpeg(Box<Jpeg>),
    Pixels { image: DynamicImage, band: u32 },
}

/// Eine geladene Datei zum Reparieren.
pub struct Source {
    pub path: PathBuf,
    kind: Kind,
    /// EXIF-Ausrichtung der JPEG-Daten (die Bruchstellen liegen im ungedrehten Raster)
    orientation: Orientation,
    /// JPEG-Daten stammen aus einer RAW-Datei (beim Speichern deren EXIF übernehmen)
    raw: bool,
}

/// JPEG-Daten zum verlustfreien Reparieren: die Datei selbst oder das in eine RAW-Datei
/// eingebettete JPEG (dann `true`).
fn jpeg_data(path: &Path, data: &[u8]) -> Option<(Vec<u8>, bool)> {
    if data.starts_with(&[0xFF, 0xD8]) {
        return Some((data.to_vec(), false));
    }
    if !matches!(fotocore::group::kind_of(path), Some(fotocore::group::Kind::Raw)) {
        return None;
    }
    match fotocore::preview::source_jpeg(path) {
        Ok(Some(b)) => Some((b, true)),
        Ok(None) => None,
        Err(e) => {
            log::info!("Reparatur: eingebettetes JPEG von {} nicht lesbar ({e:#})", path.display());
            None
        }
    }
}

/// Ergebnis von [`Source::render`].
pub struct Rendered {
    pub image: DynamicImage,
    /// verlustfrei reparierte JPEG-Datei (dann diese Bytes speichern)
    pub jpeg: Option<Vec<u8>>,
}

impl Source {
    /// Lädt `path` und sucht die Bruchstellen: erst verlustfrei in den JPEG-Daten, findet sich
    /// dort nichts (oder ist es kein Baseline-JPEG), auf den Pixeln.
    pub fn analyze(path: &Path) -> Result<(Source, Vec<Damage>)> {
        let data = std::fs::read(path).with_context(|| format!("{} lesen", path.display()))?;
        if let Some((jpeg, raw)) = jpeg_data(path, &data) {
            match Jpeg::parse(&jpeg) {
                Ok(j) => {
                    let found = j.detect_all();
                    if !found.is_empty() {
                        return Ok((Source { path: path.to_path_buf(), kind: Kind::Jpeg(Box::new(j)), orientation: orientation(&jpeg), raw }, found));
                    }
                }
                Err(e) => log::info!("Reparatur: {} nicht verlustfrei ({e:#}), versuche die Pixel", path.display()),
            }
        }
        let image = crate::decode::decode(path)?;
        let band = crate::repair::jpeg_band(&data);
        let found = crate::repair::detect_all(&image, band);
        let band = band.or_else(|| found.first().map(|d| d.band)).unwrap_or(8).max(1);
        Ok((Source { path: path.to_path_buf(), kind: Kind::Pixels { image, band }, orientation: Orientation::NoTransforms, raw: false }, found))
    }

    /// Lädt `path` so wie bei der Suche (`lossless` = in den JPEG-Daten), ohne neu zu suchen.
    pub fn load(path: &Path, lossless: bool, band: u32) -> Result<Source> {
        if lossless {
            let data = std::fs::read(path).with_context(|| format!("{} lesen", path.display()))?;
            let (jpeg, raw) = jpeg_data(path, &data).context("keine JPEG-Daten")?;
            return Ok(Source { path: path.to_path_buf(), kind: Kind::Jpeg(Box::new(Jpeg::parse(&jpeg)?)), orientation: orientation(&jpeg), raw });
        }
        Ok(Source { path: path.to_path_buf(), kind: Kind::Pixels { image: crate::decode::decode(path)?, band: band.max(1) }, orientation: Orientation::NoTransforms, raw: false })
    }

    pub fn units(&self) -> Units {
        match &self.kind {
            Kind::Jpeg(j) => {
                let (band, step) = j.steps();
                Units { scale: 8, step, band, size: j.grid_size(), lossless: true, turned: self.orientation != Orientation::NoTransforms }
            }
            Kind::Pixels { image, band } => Units { scale: 1, step: 1, band: *band, size: (image.width(), image.height()), lossless: false, turned: false },
        }
    }

    /// Das Bild mit den Bruchstellen `breaks` (nacheinander) behoben; leer = unverändert.
    pub fn render(&self, breaks: &[Damage]) -> Result<Rendered> {
        match &self.kind {
            Kind::Jpeg(j) => {
                let bytes = j.with_breaks(breaks);
                // ohne EXIF-Drehung: Bruchstellen liegen im Raster der gespeicherten Daten
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).context("reparierte Datei dekodieren")?;
                Ok(Rendered { image, jpeg: Some(bytes) })
            }
            Kind::Pixels { image, .. } => Ok(Rendered { image: crate::repair::apply_all(image, breaks), jpeg: None }),
        }
    }

    /// Ein Ergebnis von [`Source::render`] so gedreht, wie das Foto angezeigt wird.
    pub fn oriented(&self, mut image: DynamicImage) -> DynamicImage {
        image.apply_orientation(self.orientation);
        image
    }

    /// Wie [`Source::save`], danach noch Bearbeitungsschritte (Drehen, Zuschneiden) auf dem
    /// richtig gedrehten Bild. Mit Schritten wird neu kodiert; EXIF bleibt erhalten
    /// (Ausrichtung danach „normal“).
    pub fn save_edited(&self, breaks: &[Damage], steps: &[crate::ops::Op], dest: &Path) -> Result<()> {
        if steps.is_empty() {
            return self.save(breaks, dest);
        }
        let mut image = self.oriented(self.render(breaks)?.image);
        for op in steps {
            image = crate::ops::apply(&image, *op);
        }
        let jpeg = matches!(fotocore::group::kind_of(dest), Some(fotocore::group::Kind::Jpeg));
        let meta = match (jpeg, self.raw) {
            (false, _) => Default::default(),
            (true, true) => crate::decode::SourceMeta { exif: fotocore::raw::raw_exif_tiff(&self.path), icc: None },
            (true, false) => crate::decode::read_meta(&self.path),
        };
        crate::ops::save(&image, dest, meta)
    }

    /// Speichert das Ergebnis für `breaks` nach `dest` (Original ersetzen: alte Fassung in den
    /// Papierkorb). Verlustfrei reparierte JPEGs werden unverändert geschrieben.
    pub fn save(&self, breaks: &[Damage], dest: &Path) -> Result<()> {
        let r = self.render(breaks)?;
        let jpeg = matches!(fotocore::group::kind_of(dest), Some(fotocore::group::Kind::Jpeg));
        match r.jpeg {
            // aus einer RAW-Datei: deren EXIF-Daten mitnehmen (Datum, Kamera, Ausrichtung)
            Some(bytes) if jpeg && self.raw => crate::ops::save_bytes(&fotocore::raw::with_raw_exif(bytes, &self.path), dest),
            Some(bytes) if jpeg => crate::ops::save_bytes(&bytes, dest),
            _ => {
                let meta = if jpeg { crate::decode::read_meta(&self.path) } else { Default::default() };
                crate::ops::save(&r.image, dest, meta)
            }
        }
    }
}

/// EXIF-Ausrichtung eines JPEG (ohne Angabe: unverändert).
fn orientation(data: &[u8]) -> Orientation {
    use image::ImageDecoder;
    image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(data))
        .ok()
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(Orientation::NoTransforms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_at_snaps_to_blocks() {
        let u = Units { scale: 8, step: 2, band: 2, size: (100, 60), lossless: true, turned: false };
        let d = u.damage_at(170.0, 77.0);
        assert_eq!((d.row, d.col, d.band), (8, 20, 2));
        let p = Units { scale: 1, step: 1, band: 16, size: (100, 60), lossless: false, turned: false };
        assert_eq!(p.damage_at(5.0, 40.0).row, 32);
    }

    #[test]
    fn color_delta_in_ycbcr() {
        let u = Units { scale: 8, step: 2, band: 2, size: (10, 10), lossless: true, turned: false };
        assert_eq!(u.color_delta([10.0, 10.0, 10.0]), [10, 0, 0]);
        let p = Units { lossless: false, ..u };
        assert_eq!(p.color_delta([1.0, -2.0, 3.0]), [1, -2, 3]);
    }

    #[test]
    fn intact_png_has_no_breaks_and_renders_unchanged() {
        let dir = std::env::temp_dir().join(format!("fotoedit_src_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("weihnachtsmarkt.png");
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([(x * 3) as u8, (y * 5) as u8, 70])).save(&p).unwrap();
        let (src, found) = Source::analyze(&p).unwrap();
        assert!(found.is_empty());
        assert!(!src.units().lossless);
        let r = src.render(&[]).unwrap();
        assert_eq!(r.image.to_rgb8(), image::open(&p).unwrap().to_rgb8());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drehen und Zuschneiden nach der Reparatur landen in der gespeicherten Datei.
    #[test]
    fn save_edited_rotates_and_crops() {
        let dir = std::env::temp_dir().join(format!("fotoedit_steps_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("urlaub.jpg");
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([(x * 3) as u8, (y * 5) as u8, 70])).save(&p).unwrap();
        let (src, found) = Source::analyze(&p).unwrap();
        assert!(found.is_empty());
        let dest = dir.join("urlaub_bearbeitet.jpg");
        let steps = [crate::ops::Op::Rotate90 { quarters: 1 }, crate::ops::Op::Crop { x: 0.0, y: 0.0, w: 1.0, h: 0.5 }];
        src.save_edited(&[], &steps, &dest).unwrap();
        let out = image::open(&dest).unwrap();
        assert_eq!((out.width(), out.height()), (48, 32));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod raw_tests {
    use super::*;

    /// Nur von Hand: `FOTOEDIT_RAW=<raw-datei>;<ziel.jpg>` – suchen, speichern, EXIF ausgeben.
    #[test]
    #[ignore]
    fn repair_raw_file() {
        let Ok(v) = std::env::var("FOTOEDIT_RAW") else { return };
        let (src, dest) = v.split_once(';').unwrap();
        let (s, found) = Source::analyze(Path::new(src)).unwrap();
        eprintln!("verlustfrei {}, {} Bruchstelle(n), gedreht {}", s.units().lossless, found.len(), s.units().turned);
        // optional `FOTOEDIT_STEPS=1`: danach rechts drehen und die obere Hälfte behalten
        let steps = if std::env::var_os("FOTOEDIT_STEPS").is_some() {
            vec![crate::ops::Op::Rotate90 { quarters: 1 }, crate::ops::Op::Crop { x: 0.0, y: 0.0, w: 1.0, h: 0.5 }]
        } else {
            Vec::new()
        };
        s.save_edited(&found, &steps, Path::new(dest)).unwrap();
        // optional Ausschnitt (`FOTOEDIT_CROP=x,y,b,h`) als `<ziel>.crop.png`
        if let Ok(c) = std::env::var("FOTOEDIT_CROP") {
            let v: Vec<u32> = c.split(',').map(|t| t.parse().unwrap()).collect();
            let img = s.render(&found).unwrap().image;
            img.crop_imm(v[0], v[1], v[2], v[3]).save(format!("{dest}.crop.png")).unwrap();
        }
        let m = fotocore::meta::read(Path::new(dest), false);
        eprintln!("EXIF: {:?} {} {} {}", m.taken, m.make, m.model, m.lens);
    }
}
