//! Prüft RAW-Dateien: eingebettete Vorschau, Ausrichtung und EXIF.
//! `cargo run -p fotocore --example raw_probe -- <datei|ordner> [ausgabeordner]`
//! Mit Ausgabeordner werden die Bildschirmvorschauen dort als JPEG abgelegt.

use std::path::{Path, PathBuf};

fn main() {
    let mut args = std::env::args().skip(1);
    let src = PathBuf::from(args.next().expect("Datei oder Ordner angeben"));
    let out = args.next().map(PathBuf::from);
    let files: Vec<PathBuf> = if src.is_dir() {
        let mut v: Vec<_> = std::fs::read_dir(&src).unwrap().flatten().map(|e| e.path()).collect();
        v.sort();
        v
    } else {
        vec![src]
    };
    for f in files {
        probe(&f, out.as_deref());
    }
}

fn probe(f: &Path, out: Option<&Path>) {
    let t = std::time::Instant::now();
    let e = fotocore::raw::find_preview(f);
    let t_find = t.elapsed();
    let m = fotocore::meta::read(f, false);
    let t_meta = t.elapsed() - t_find;
    let s = fotocore::meta::shooting(f).unwrap_or_default();
    println!("{}", f.file_name().unwrap().to_string_lossy());
    match e {
        Some(e) => println!("  Vorschau {}×{} ({} KB), Ausrichtung {}  [{:?}]", e.width, e.height, e.len / 1024, e.orientation, t_find),
        None => println!("  keine Vorschau"),
    }
    println!("  {} | {} {} | {} | {:?} | Objektiv {} | {} {} {} ISO {}  [{:?}]", m.source, m.make, m.model, s.camera, m.taken, s.lens, s.focal, s.aperture, s.shutter, s.iso, t_meta);
    if let Some(out) = out {
        let t = std::time::Instant::now();
        match fotocore::preview::render(f) {
            Ok(Some((_, screen))) => {
                let p = out.join(format!("{}.jpg", f.file_name().unwrap().to_string_lossy()));
                screen.to_rgb8().save(&p).unwrap();
                println!("  Bildschirmvorschau {}×{} [{:?}]", screen.width(), screen.height(), t.elapsed());
            }
            Ok(None) => println!("  render: nicht unterstützt"),
            Err(e) => println!("  render: {e:#}"),
        }
    }
}
