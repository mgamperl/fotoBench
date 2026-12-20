//! Bearbeitungsschritte (Zuschneiden, Geraderichten, Drehen, Spiegeln, Größe) und Speichern
//! (überschreiben oder als Kopie) – ohne Oberfläche.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use image::{DynamicImage, ImageEncoder};

/// Bearbeitungsschritt.
#[derive(Debug, Clone, Copy)]
pub enum Op {
    /// Zuschnitt, normiert auf 0..1 (x, y, Breite, Höhe) bezogen auf das gedrehte Bild.
    Crop { x: f32, y: f32, w: f32, h: f32 },
    /// Neue Größe in Pixeln.
    Resize { w: u32, h: u32 },
    /// Um 90° drehen: 1 = im Uhrzeigersinn, 3 = gegen den Uhrzeigersinn, 2 = 180°.
    Rotate90 { quarters: u8 },
    /// Spiegeln: `horizontal` = links/rechts tauschen, sonst oben/unten.
    Flip { horizontal: bool },
    /// Gerade richten um `angle` Grad (positiv = im Uhrzeigersinn) und danach
    /// zuschneiden; der Zuschnitt (0..1) bezieht sich auf die gedrehte Fläche
    /// in der Größe des Originals.
    Straighten { angle: f32, x: f32, y: f32, w: f32, h: f32 },
}

pub fn apply(img: &DynamicImage, op: Op) -> DynamicImage {
    match op {
        Op::Crop { x, y, w, h } => {
            let (iw, ih) = (img.width() as f32, img.height() as f32);
            let x0 = (x * iw).round().clamp(0.0, iw - 1.0) as u32;
            let y0 = (y * ih).round().clamp(0.0, ih - 1.0) as u32;
            let cw = ((w * iw).round() as u32).clamp(1, img.width() - x0);
            let ch = ((h * ih).round() as u32).clamp(1, img.height() - y0);
            img.crop_imm(x0, y0, cw, ch)
        }
        Op::Resize { w, h } => img.resize_exact(w.max(1), h.max(1), image::imageops::FilterType::Lanczos3),
        Op::Rotate90 { quarters } => match quarters % 4 {
            1 => img.rotate90(),
            2 => img.rotate180(),
            3 => img.rotate270(),
            _ => img.clone(),
        },
        Op::Flip { horizontal: true } => img.fliph(),
        Op::Flip { horizontal: false } => img.flipv(),
        Op::Straighten { angle, x, y, w, h } => straighten(img, angle, x, y, w, h),
    }
}

/// Dreht um `angle` Grad um die Bildmitte (bilinear) und schneidet gleichzeitig zu:
/// Es werden nur die Pixel des Zuschnitts berechnet.
fn straighten(img: &DynamicImage, angle: f32, x: f32, y: f32, w: f32, h: f32) -> DynamicImage {
    if angle.abs() < 0.01 {
        return apply(img, Op::Crop { x, y, w, h });
    }
    let src = img.to_rgba8();
    let (iw, ih) = (src.width() as f32, src.height() as f32);
    let x0 = (x * iw).round();
    let y0 = (y * ih).round();
    let ow = ((w * iw).round() as u32).max(1);
    let oh = ((h * ih).round() as u32).max(1);
    let (cx, cy) = (iw / 2.0, ih / 2.0);
    let (s, c) = (-angle.to_radians()).sin_cos();
    let mut out = image::RgbaImage::new(ow, oh);
    let px = |xi: i64, yi: i64| -> [f32; 4] {
        if xi < 0 || yi < 0 || xi >= src.width() as i64 || yi >= src.height() as i64 {
            return [0.0, 0.0, 0.0, 255.0];
        }
        let p = src.get_pixel(xi as u32, yi as u32).0;
        [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
    };
    for (ox, oy, o) in out.enumerate_pixels_mut() {
        // Zielpunkt (Pixelmitte) auf der gedrehten Fläche -> Quelle
        let qx = x0 + ox as f32 + 0.5 - cx;
        let qy = y0 + oy as f32 + 0.5 - cy;
        let sx = c * qx - s * qy + cx - 0.5;
        let sy = s * qx + c * qy + cy - 0.5;
        let (fx, fy) = (sx.floor(), sy.floor());
        let (tx, ty) = (sx - fx, sy - fy);
        let (xi, yi) = (fx as i64, fy as i64);
        let (a, b, d, e) = (px(xi, yi), px(xi + 1, yi), px(xi, yi + 1), px(xi + 1, yi + 1));
        let mut v = [0u8; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * tx;
            let bot = d[k] + (e[k] - d[k]) * tx;
            v[k] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
        }
        *o = image::Rgba(v);
    }
    DynamicImage::ImageRgba8(out)
}

/// Größter zentrierter Zuschnitt (normiert 0..1) mit Seitenverhältnis `aspect`
/// (Breite/Höhe in Pixeln), der nach Drehen um `angle` Grad keine leeren Ecken hat.
pub fn inscribed(angle: f32, img_w: f32, img_h: f32, aspect: f32) -> (f32, f32) {
    let (s, c) = (angle.to_radians().sin().abs(), angle.to_radians().cos().abs());
    let w = (img_w / (c + s / aspect)).min(img_h / (s + c / aspect));
    let h = w / aspect;
    ((w / img_w).min(1.0), (h / img_h).min(1.0))
}

/// Liegt der normierte Punkt `p` (0..1 der Fläche) nach Drehen um `angle` noch im Bild?
pub fn inside_rotated(px: f32, py: f32, angle: f32, img_w: f32, img_h: f32) -> bool {
    let (qx, qy) = ((px - 0.5) * img_w, (py - 0.5) * img_h);
    let (s, c) = (-angle.to_radians()).sin_cos();
    let sx = c * qx - s * qy;
    let sy = s * qx + c * qy;
    sx.abs() <= img_w / 2.0 + 0.5 && sy.abs() <= img_h / 2.0 + 0.5
}

/// Formate, die beim Überschreiben im Originalformat geschrieben werden können.
pub fn can_overwrite(path: &Path) -> bool {
    matches!(ext(path).as_str(), "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "tif" | "tiff" | "bmp" | "webp")
}

fn ext(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Ginge die Datei beim Überschreiben endgültig verloren (Laufwerk ohne Papierkorb)?
pub fn overwrite_is_permanent(path: &Path) -> bool {
    path.exists() && !fotocore::os::has_trash(path)
}

/// Freier Name für die Kopie: `<name>_bearbeitet.<ext>`, `<name>_bearbeitet_2.<ext>` …
/// Nicht beschreibbare Formate (RAF, HEIF …) werden als JPG gespeichert.
pub fn copy_path(src: &Path) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = if can_overwrite(src) {
        src.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "jpg".into())
    } else {
        "jpg".into()
    };
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}_bearbeitet.{ext}") } else { format!("{stem}_bearbeitet_{n}.{ext}") };
        let p = src.with_file_name(name);
        if !p.exists() {
            return p;
        }
        n += 1;
    }
}

/// Speichert `img` nach `dest` (Format nach Endung). EXIF des Originals wird bei JPEG
/// übernommen, Orientierung auf „normal“ und Bildgröße angepasst.
/// Geschrieben wird erst in eine temporäre Datei, die dann das Ziel ersetzt. Gibt es das
/// Ziel schon (Original überschreiben, „Speichern unter“ auf eine vorhandene Datei), kommt
/// die alte Datei vorher in den Papierkorb – auf Laufwerken ohne Papierkorb wird sie
/// endgültig ersetzt (die Oberfläche warnt davor, siehe [`overwrite_is_permanent`]).
pub fn save(img: &DynamicImage, dest: &Path, meta: crate::decode::SourceMeta) -> Result<()> {
    let tmp = dest.with_file_name(format!(
        "{}.fotoviewer.tmp",
        dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    ));
    let res = write(img, dest, &tmp, meta);
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return res;
    }
    replace(&tmp, dest)
}

/// Schreibt fertige Dateibytes (z. B. ein verlustfrei repariertes JPEG) nach `dest` – wie
/// [`save`] über eine temporäre Datei, ein vorhandenes Ziel kommt in den Papierkorb.
pub fn save_bytes(bytes: &[u8], dest: &Path) -> Result<()> {
    let tmp = dest.with_file_name(format!(
        "{}.fotoviewer.tmp",
        dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    ));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("{} schreiben", tmp.display()));
    }
    replace(&tmp, dest)
}

/// Temporäre Datei an die Stelle von `dest` setzen (altes Ziel in den Papierkorb).
fn replace(tmp: &Path, dest: &Path) -> Result<()> {
    if dest.exists() && fotocore::os::has_trash(dest) {
        if let Err(e) = fotocore::os::trash(&[dest], true) {
            let _ = std::fs::remove_file(tmp);
            return Err(e.context(format!("Alte Datei {} in den Papierkorb legen – nichts überschrieben", dest.display())));
        }
    }
    std::fs::rename(tmp, dest).with_context(|| format!("{} ersetzen (die alte Datei liegt im Papierkorb)", dest.display()))?;
    // veraltete Vorschauen aus dem gemeinsamen Cache entfernen
    let (t, s) = fotocore::preview::preview_paths(dest);
    let _ = std::fs::remove_file(t);
    let _ = std::fs::remove_file(s);
    Ok(())
}

fn write(img: &DynamicImage, dest: &Path, tmp: &Path, meta: crate::decode::SourceMeta) -> Result<()> {
    let file = std::fs::File::create(tmp).with_context(|| format!("{} anlegen", tmp.display()))?;
    let mut w = std::io::BufWriter::new(file);
    match ext(dest).as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => {
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 92);
            if let Some(mut exif) = meta.exif {
                patch_exif(&mut exif, img.width(), img.height());
                // ein APP1-Segment fasst höchstens 65535 - 2 - 6 Bytes
                if exif.len() <= 65527 {
                    let _ = enc.set_exif_metadata(exif);
                }
            }
            if let Some(icc) = meta.icc {
                let _ = enc.set_icc_profile(icc);
            }
            let rgb = img.to_rgb8();
            enc.write_image(&rgb, rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)?;
        }
        "png" => img.write_to(&mut w, image::ImageFormat::Png)?,
        "tif" | "tiff" => img.write_to(&mut w, image::ImageFormat::Tiff)?,
        "bmp" => DynamicImage::ImageRgb8(img.to_rgb8()).write_to(&mut w, image::ImageFormat::Bmp)?,
        "webp" => DynamicImage::ImageRgba8(img.to_rgba8()).write_to(&mut w, image::ImageFormat::WebP)?,
        e => bail!("Speichern als .{e} wird nicht unterstützt"),
    }
    use std::io::Write;
    w.flush()?;
    Ok(())
}

/// Setzt in rohen EXIF-Daten (TIFF-Struktur) Orientierung = 1 und
/// PixelXDimension/PixelYDimension auf die neue Größe. Fehlerhafte Daten bleiben unverändert.
pub fn patch_exif(tiff: &mut [u8], width: u32, height: u32) {
    let le = match tiff.get(0..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return,
    };
    let rd16 = |b: &[u8], o: usize| -> Option<u16> {
        let s: [u8; 2] = b.get(o..o + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    };
    let rd32 = |b: &[u8], o: usize| -> Option<u32> {
        let s: [u8; 4] = b.get(o..o + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    };
    // Liefert (Eintragsoffset, Typ) eines Tags im IFD.
    let find = |b: &[u8], ifd: usize, tag: u16| -> Option<(usize, u16)> {
        let n = rd16(b, ifd)? as usize;
        (0..n).map(|i| ifd + 2 + i * 12).find(|&e| rd16(b, e) == Some(tag)).map(|e| (e, rd16(b, e + 2).unwrap_or(0)))
    };
    let set = |b: &mut [u8], entry: usize, typ: u16, v: u32| {
        let o = entry + 8;
        match typ {
            3 if o + 2 <= b.len() => {
                let bytes = if le { (v as u16).to_le_bytes() } else { (v as u16).to_be_bytes() };
                b[o..o + 2].copy_from_slice(&bytes);
            }
            4 if o + 4 <= b.len() => {
                let bytes = if le { v.to_le_bytes() } else { v.to_be_bytes() };
                b[o..o + 4].copy_from_slice(&bytes);
            }
            _ => {}
        }
    };
    let Some(ifd0) = rd32(tiff, 4).map(|v| v as usize) else { return };
    if let Some((e, t)) = find(tiff, ifd0, 0x0112) {
        set(tiff, e, t, 1);
    }
    let exif_ifd = find(tiff, ifd0, 0x8769).and_then(|(e, _)| rd32(tiff, e + 8)).map(|v| v as usize);
    if let Some(ifd) = exif_ifd {
        if let Some((e, t)) = find(tiff, ifd, 0xA002) {
            set(tiff, e, t, width);
        }
        if let Some((e, t)) = find(tiff, ifd, 0xA003) {
            set(tiff, e, t, height);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimales TIFF (little endian): IFD0 mit Orientation=6 und Exif-Zeiger,
    /// Exif-IFD mit PixelXDimension (LONG) und PixelYDimension (SHORT).
    fn sample_tiff() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"II*\0");
        b.extend_from_slice(&8u32.to_le_bytes());
        // IFD0 @8: 2 Einträge
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        let exif_off: u32 = 8 + 2 + 24 + 4;
        b.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0]);
        b.extend_from_slice(&exif_off.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        // Exif-IFD
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&[0x02, 0xA0, 4, 0, 1, 0, 0, 0]);
        b.extend_from_slice(&6240u32.to_le_bytes());
        b.extend_from_slice(&[0x03, 0xA0, 3, 0, 1, 0, 0, 0, 0x40, 0x10, 0, 0]);
        b.extend_from_slice(&0u32.to_le_bytes());
        b
    }

    #[test]
    fn patches_orientation_and_size() {
        let mut t = sample_tiff();
        patch_exif(&mut t, 1000, 700);
        assert_eq!(u16::from_le_bytes([t[18], t[19]]), 1);
        let exif = 38usize;
        assert_eq!(u32::from_le_bytes(t[exif + 10..exif + 14].try_into().unwrap()), 1000);
        assert_eq!(u16::from_le_bytes([t[exif + 22], t[exif + 23]]), 700);
        // kaputte Daten: keine Panik
        patch_exif(&mut [1, 2, 3], 1, 1);
        patch_exif(&mut b"II*\0\xff\xff\0\0".to_vec(), 1, 1);
    }

    #[test]
    fn crop_resize_and_save_with_exif() {
        let dir = std::env::temp_dir().join(format!("fotoviewer_edit_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(100, 50, image::Rgb([1, 2, 3])));
        let c = apply(&img, Op::Crop { x: 0.1, y: 0.2, w: 0.5, h: 0.6 });
        assert_eq!((c.width(), c.height()), (50, 30));
        let r = apply(&c, Op::Resize { w: 25, h: 15 });
        assert_eq!((r.width(), r.height()), (25, 15));

        let src = dir.join("a.jpg");
        std::fs::write(&src, b"x").unwrap();
        let dest = copy_path(&src);
        assert_eq!(dest, dir.join("a_bearbeitet.jpg"));
        save(&r, &dest, crate::decode::SourceMeta { exif: Some(sample_tiff()), icc: None }).unwrap();
        assert_eq!(copy_path(&src), dir.join("a_bearbeitet_2.jpg"));
        let back = read_exif_orientation(&dest);
        assert_eq!(back, Some(1));
        let d = crate::decode::decode(&dest).unwrap();
        assert_eq!((d.width(), d.height()), (25, 15));
        assert_eq!(copy_path(&dir.join("x.RAF")), dir.join("x_bearbeitet.jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_and_straighten() {
        let mut img = image::RgbImage::from_pixel(200, 100, image::Rgb([10, 20, 30]));
        img.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        let img = DynamicImage::ImageRgb8(img);
        let r = apply(&img, Op::Rotate90 { quarters: 1 });
        // Spiegeln behält die Größe und tauscht die Pixel
        let mut px = image::RgbaImage::new(3, 2);
        px.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        let src = DynamicImage::ImageRgba8(px);
        let h = apply(&src, Op::Flip { horizontal: true }).to_rgba8();
        assert_eq!((h.width(), h.height()), (3, 2));
        assert_eq!(h.get_pixel(2, 0).0, [255, 0, 0, 255]);
        let v = apply(&src, Op::Flip { horizontal: false }).to_rgba8();
        assert_eq!(v.get_pixel(0, 1).0, [255, 0, 0, 255]);
        assert_eq!((r.width(), r.height()), (100, 200));
        assert_eq!(r.to_rgb8().get_pixel(99, 0).0, [255, 0, 0], "links oben wandert nach rechts oben");
        // 0° = normaler Zuschnitt
        let s = apply(&img, Op::Straighten { angle: 0.0, x: 0.0, y: 0.0, w: 0.5, h: 0.5 });
        assert_eq!((s.width(), s.height()), (100, 50));
        // gedreht, innerer Zuschnitt: keine schwarzen Ecken
        let (w, h) = inscribed(5.0, 200.0, 100.0, 2.0);
        assert!(w < 1.0 && h < 1.0 && (w * 200.0 / (h * 100.0) - 2.0).abs() < 1e-3);
        let s = apply(&img, Op::Straighten { angle: 5.0, x: 0.5 - w / 2.0, y: 0.5 - h / 2.0, w, h }).to_rgba8();
        for p in [s.get_pixel(0, 0), s.get_pixel(s.width() - 1, s.height() - 1)] {
            assert_eq!(&p.0[..3], &[10, 20, 30]);
        }
        assert!(inside_rotated(0.5, 0.5, 30.0, 200.0, 100.0));
        assert!(!inside_rotated(0.0, 0.0, 10.0, 200.0, 100.0));
        assert!(inside_rotated(0.0, 0.0, 0.0, 200.0, 100.0));
    }

    fn read_exif_orientation(p: &Path) -> Option<u16> {
        let raw = crate::decode::read_meta(p).exif?;
        Some(u16::from_le_bytes([raw[18], raw[19]]))
    }

    /// `FOTOVIEWER_JPG=<foto.jpg> cargo test -p fotoviewer real_jpeg -- --ignored`
    #[test]
    #[ignore]
    fn real_jpeg_keeps_exif() {
        let Some(src) = std::env::var_os("FOTOVIEWER_JPG").map(PathBuf::from) else { return };
        let img = crate::decode::decode(&src).unwrap();
        let out = apply(&img, Op::Resize { w: 600, h: 400 });
        let dest = std::env::temp_dir().join("fotoviewer_real_test.jpg");
        save(&out, &dest, crate::decode::read_meta(&src)).unwrap();
        let m = fotocore::meta::read(&dest, false);
        assert_eq!(m.source, "EXIF");
        assert!(!m.model.is_empty());
        let raw = crate::decode::read_meta(&dest);
        assert!(raw.icc.is_some() == crate::decode::read_meta(&src).icc.is_some());
        println!("{:?} {} {}", m.taken, m.model, m.lens);
        let _ = std::fs::remove_file(dest);
    }
}
