//! Mehrere Dateien auf einmal bearbeiten (Galerie in fotoLib): drehen, spiegeln oder
//! reparieren und gleich speichern – ohne Oberfläche, eine Datei je Aufruf.
//!
//! Gespeichert wird wie im Editor: über das Original (die alte Fassung kommt in den
//! Papierkorb) oder als Kopie `<name>_bearbeitet.<ext>`. Formate, die sich nicht
//! schreiben lassen (RAW, HEIF), werden beim Überschreiben übersprungen; als Kopie
//! werden sie JPG.

use std::path::{Path, PathBuf};

use crate::ops::{self, Op};

/// Was mit jeder Datei geschieht.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BatchOp {
    /// Um 90° drehen: 1 = rechts, 3 = links
    Rotate(u8),
    /// Spiegeln: `true` = links/rechts
    Flip(bool),
    /// Beschädigte Stelle reparieren ([`crate::repair`])
    Repair,
}

/// Ergebnis für eine Datei.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Gespeichert nach (Original oder Kopie)
    Saved(PathBuf),
    /// Reparieren: nichts Beschädigtes gefunden, Datei unverändert
    Intact,
    /// Format lässt sich nicht überschreiben, Datei unverändert
    Skipped,
}

/// Bearbeitet `src` mit `op` und speichert über das Original (`overwrite`) oder als Kopie.
pub fn apply_file(src: &Path, op: BatchOp, overwrite: bool) -> anyhow::Result<Outcome> {
    if overwrite && !ops::can_overwrite(src) {
        return Ok(Outcome::Skipped);
    }
    let dest = if overwrite { src.to_path_buf() } else { ops::copy_path(src) };
    let jpeg = matches!(fotocore::group::kind_of(&dest), Some(fotocore::group::Kind::Jpeg));
    let meta = || if jpeg { crate::decode::read_meta(src) } else { Default::default() };
    match op {
        BatchOp::Repair => {
            let Some(r) = crate::repair::repair_path(src, None)? else { return Ok(Outcome::Intact) };
            log::info!("Reparatur von {}: {} Bruchstelle(n), verlustfrei: {}", src.display(), r.breaks, r.jpeg.is_some());
            match r.jpeg {
                Some(bytes) if jpeg => ops::save_bytes(&bytes, &dest)?,
                _ => ops::save(&r.image, &dest, meta())?,
            }
        }
        BatchOp::Rotate(quarters) => {
            let img = crate::decode::decode(src)?;
            ops::save(&ops::apply(&img, Op::Rotate90 { quarters }), &dest, meta())?;
        }
        BatchOp::Flip(horizontal) => {
            let img = crate::decode::decode(src)?;
            ops::save(&ops::apply(&img, Op::Flip { horizontal }), &dest, meta())?;
        }
    }
    Ok(Outcome::Saved(dest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotoedit_batch_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample(dir: &Path) -> PathBuf {
        let img = image::RgbImage::from_fn(64, 32, |x, y| image::Rgb([(x * 4) as u8, (y * 8) as u8, 90]));
        let p = dir.join("urlaub.png");
        img.save(&p).unwrap();
        p
    }

    #[test]
    fn rotate_as_copy_keeps_original() {
        let dir = test_dir("rot");
        let src = sample(&dir);
        let out = apply_file(&src, BatchOp::Rotate(1), false).unwrap();
        let Outcome::Saved(dest) = out else { panic!("{out:?}") };
        assert_eq!(dest.file_name().unwrap(), "urlaub_bearbeitet.png");
        assert_eq!(image::image_dimensions(&dest).unwrap(), (32, 64));
        assert_eq!(image::image_dimensions(&src).unwrap(), (64, 32));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repair_leaves_intact_file_alone() {
        let dir = test_dir("rep");
        let src = sample(&dir);
        assert_eq!(apply_file(&src, BatchOp::Repair, true).unwrap(), Outcome::Intact);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_is_skipped_when_overwriting() {
        let dir = test_dir("raw");
        let src = dir.join("DSCF0001.RAF");
        std::fs::write(&src, b"kein echtes RAW").unwrap();
        assert_eq!(apply_file(&src, BatchOp::Flip(true), true).unwrap(), Outcome::Skipped);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
