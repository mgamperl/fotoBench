//! Kalibrieren der Kopfdrehung: `facepose <bild>…` – je Gesicht Rahmen, Merkmalspunkte,
//! Nasenversatz und geschätzte Drehung (`fotocore::faces::estimate_yaw`).
//! `FACEPOSE_SHEET=<datei.jpg>`: alle Gesichter (mit eingezeichneten Punkten) als
//! Übersicht, 8 je Zeile in Ausgabereihenfolge. `FACEPOSE_MIN=<anteil>`: nur Gesichter ab
//! dieser Höhe (Anteil der Bildhöhe).

use std::time::Instant;

use image::{imageops, Rgb, RgbImage};

const CELL: u32 = 192;

fn main() -> anyhow::Result<()> {
    let mut e = fotofaces::engine::Engine::load(true)?;
    println!("Gerät: {}", e.device);
    let sheet = std::env::var_os("FACEPOSE_SHEET");
    let min: f32 = std::env::var("FACEPOSE_MIN").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let mut cells: Vec<RgbImage> = Vec::new();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // @liste.txt: Pfade zeilenweise
    if let Some(list) = args.first().and_then(|a| a.strip_prefix('@')).map(str::to_string) {
        args = std::fs::read_to_string(list)?.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    }
    for arg in args {
        let t = Instant::now();
        let img = match fotofaces::scan::load_image(std::path::Path::new(&arg)) {
            Ok(i) => i.to_rgb8(),
            Err(err) => {
                println!("{arg}: {err:#}");
                continue;
            }
        };
        let tl = t.elapsed();
        let t = Instant::now();
        let faces = e.detect(&img)?;
        println!("{arg}: {}×{}, laden {tl:?}, Erkennung {:?}", img.width(), img.height(), t.elapsed());
        for f in faces.iter().filter(|f| f.h / img.height() as f32 >= min) {
            let r = fotocore::faces::nose_offset(&f.kps);
            let yaw = fotocore::faces::estimate_yaw(&f.kps);
            let kps: Vec<String> = f.kps.iter().map(|(x, y)| format!("({x:.0},{y:.0})")).collect();
            println!(
                "  #{:<3} x={:.3} y={:.3} h={:.3} score={:.2}  Punkte {}  Versatz {:?}  yaw {:?}",
                cells.len(),
                f.x / img.width() as f32,
                f.y / img.height() as f32,
                f.h / img.height() as f32,
                f.score,
                kps.join(" "),
                r.map(|v| (v * 100.0).round() / 100.0),
                yaw.map(|v| v.round())
            );
            if sheet.is_some() {
                let (x0, y0) = (f.x.max(0.0) as u32, f.y.max(0.0) as u32);
                let mut c = imageops::crop_imm(&img, x0, y0, (f.w as u32).min(img.width() - x0), (f.h as u32).min(img.height() - y0)).to_image();
                let dot = (c.width() / 40).max(2) as i32;
                for (x, y) in f.kps {
                    for dx in -dot..=dot {
                        for dy in -dot..=dot {
                            let (px, py) = (x as i32 - x0 as i32 + dx, y as i32 - y0 as i32 + dy);
                            if px >= 0 && py >= 0 && (px as u32) < c.width() && (py as u32) < c.height() {
                                c.put_pixel(px as u32, py as u32, Rgb([255, 0, 0]));
                            }
                        }
                    }
                }
                cells.push(imageops::resize(&c, CELL, CELL, imageops::FilterType::Triangle));
            }
        }
    }
    if let Some(out) = sheet {
        let cols = 8u32;
        let rows = (cells.len() as u32).div_ceil(cols).max(1);
        let mut s = RgbImage::from_pixel(cols * CELL, rows * CELL, Rgb([40, 40, 40]));
        for (i, c) in cells.iter().enumerate() {
            imageops::replace(&mut s, c, ((i as u32 % cols) * CELL) as i64, ((i as u32 / cols) * CELL) as i64);
        }
        s.save(out)?;
    }
    Ok(())
}
