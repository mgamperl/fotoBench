//! Zeitmessung: `facebench <bild.jpg>` – Dekodieren, Erkennung, Merkmale (GPU und CPU).

use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let path = std::path::PathBuf::from(std::env::args().nth(1).expect("bild"));
    let t = Instant::now();
    let img = fotofaces::scan::load_image(&path)?;
    println!("laden+verkleinern {:?} ({}x{})", t.elapsed(), img.width(), img.height());
    let rgb = img.to_rgb8();
    for gpu in [true, false] {
        let t = Instant::now();
        let mut e = fotofaces::engine::Engine::load(gpu)?;
        println!("{}: Modelle {:?}", e.device, t.elapsed());
        for round in 0..3 {
            let t = Instant::now();
            let faces = e.detect(&rgb)?;
            let td = t.elapsed();
            let t = Instant::now();
            for f in &faces {
                e.embed(&rgb, f)?;
            }
            println!("  Runde {round}: Erkennung {td:?} ({} Gesichter), Merkmale {:?}", faces.len(), t.elapsed());
        }
    }
    Ok(())
}
