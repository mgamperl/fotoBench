//! „Gleiches Bild, andere Datei“ an einer Library-Kopie prüfen: führt die Duplikatsuche aus,
//! zählt die ähnlichen Gruppen und legt die Paare mit dem größten Abstand (Kandidaten für
//! Fehltreffer) als Bildbogen ab. Schreibt Prüfsummen in die Kopie – nur mit einer Kopie benutzen!
//!
//! `cargo run --release -p fotocore --example similar_groups -- <kopie.sqlite> <bogen.png> [anzahl] [ab_block]`

use std::sync::atomic::AtomicBool;

use fotocore::library::Library;
use image::{imageops::FilterType, RgbImage};

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur Kopie der library.sqlite");
    let sheet = std::env::args().nth(2).expect("Ziel für den Bildbogen (.png)");
    let n: usize = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(40);
    // optional: nur Paare ab dieser Blockabweichung zeigen (aufsteigend), z. B. 1.0
    let from: Option<f32> = std::env::args().nth(4).and_then(|s| s.parse().ok());
    let lib = Library::open(std::path::Path::new(&path))?;
    let t = std::time::Instant::now();
    let groups = fotocore::dups::find(&lib, &AtomicBool::new(false), |_| {})?;
    println!("{} Gruppen in {:.1} s", groups.len(), t.elapsed().as_secs_f32());
    let sim: Vec<_> = groups.iter().filter(|g| g.is_similar()).collect();
    let resaved: usize = sim.iter().map(|g| g.removable().filter(|(i, _)| g.resaved(*i)).count()).sum();
    println!("{} Gruppen mit gleichem Bild in anderer Datei, {resaved} löschbare Kopien davon", sim.len());
    // Paare behalten ↔ neu gespeichert mit Abstand
    let mut pairs = Vec::new();
    for g in &sim {
        let k = g.copies[g.keep].primary().to_path_buf();
        let Ok(Some(pk)) = fotocore::similar::compute(&k) else { continue };
        for (i, c) in g.copies.iter().enumerate() {
            if g.resaved(i) {
                let p = c.primary().to_path_buf();
                if let Ok(Some(pc)) = fotocore::similar::compute(&p) {
                    pairs.push(((pk.phash_distance(&pc), (pk.block_distance(&pc) * 10.0) as u32), k.clone(), p));
                }
            }
        }
    }
    pairs.sort_by_key(|p| std::cmp::Reverse(p.0 .1 * 10 + p.0 .0));
    let mut hist: std::collections::BTreeMap<u32, usize> = Default::default();
    for p in &pairs {
        *hist.entry(p.0 .1 / 5 * 5).or_default() += 1;
    }
    println!("{} Paare; Blockabweichung ×10 (in 5er-Stufen) → Anzahl: {hist:?}", pairs.len());
    let show: Vec<_> = match from {
        Some(f) => {
            let mut v: Vec<_> = pairs.iter().filter(|p| p.0 .1 as f32 / 10.0 >= f).collect();
            v.sort_by_key(|p| p.0 .1);
            v.into_iter().take(n).collect()
        }
        None => pairs.iter().take(n).collect(),
    };
    let cell = 220u32;
    let mut out = RgbImage::new(cell * 2 + 10, cell * show.len().max(1) as u32);
    for (row, (d, a, b)) in show.iter().enumerate() {
        println!("p{:>2} Block {:>4.1}  {}  |  {}", d.0, d.1 as f32 / 10.0, a.display(), b.display());
        for (col, f) in [a, b].iter().enumerate() {
            if let Ok(Some(img)) = fotocore::preview::decode_source(f) {
                let t = img.resize(cell, cell, FilterType::Triangle).to_rgb8();
                image::imageops::overlay(&mut out, &t, (col as u32 * (cell + 10)) as i64, (row as u32 * cell) as i64);
            }
        }
    }
    out.save(&sheet)?;
    Ok(())
}
