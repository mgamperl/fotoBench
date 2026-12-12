//! Setzt eine Bewertung wie fotoLib (zum Prüfen mit anderen Programmen).
//!
//! `cargo run -p fotocore --example xmp_set -- <datei.xmp|datei.jpg> <0-5> <pick|reject|none> [toDelete]`
use fotocore::xmp::{self, Labels, Pick};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        anyhow::bail!("Aufruf: xmp_set <datei.xmp|datei.jpg> <0-5> <pick|reject|none> [toDelete]");
    }
    let path = std::path::Path::new(&a[0]);
    let labels = Labels {
        rating: a[1].parse()?,
        pick: match a[2].as_str() {
            "pick" => Pick::Accepted,
            "reject" => Pick::Rejected,
            _ => Pick::None,
        },
        to_delete: a.get(3).is_some_and(|s| s.eq_ignore_ascii_case(xmp::TO_DELETE)),
    };
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "jpg" || ext == "jpeg" {
        xmp::embed_in_jpeg_file(path, &labels)?;
    } else {
        xmp::write_sidecar(path, &labels)?;
    }
    println!("{} ← {labels:?}", path.display());
    Ok(())
}
