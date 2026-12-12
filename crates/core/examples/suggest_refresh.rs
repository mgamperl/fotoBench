//! Vorschläge einer Library-Kopie neu berechnen und nach Score-Schwellen zählen.
//! Ändert die angegebene Datei – nur mit einer Kopie benutzen!
//!
//! `cargo run --release -p fotocore --example suggest_refresh -- <kopie.sqlite> [serie_sekunden]`

use fotocore::faces::{SuggestParams, refresh_suggestions};
use fotocore::library::Library;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur Kopie der library.sqlite");
    let secs: i64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(60);
    let lib = Library::open(std::path::Path::new(&path))?;
    let t = std::time::Instant::now();
    let n = refresh_suggestions(&lib, &SuggestParams { series_secs: secs, ..SuggestParams::default() })?;
    println!("Serie ±{secs}s: {n} Vorschläge in {:?}", t.elapsed());
    for thr in [0.60, 0.65, 0.70, 0.75, 0.80] {
        let c: i64 = lib.conn.query_row("SELECT COUNT(*) FROM faces WHERE state = 'suggested' AND suggested_score >= ?1", [thr], |r| r.get(0))?;
        println!("  ab {:.0} %: {c}", thr * 100.0);
    }
    Ok(())
}
