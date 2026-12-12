//! Verschiebt Vorschauen/Gesichtsausschnitte ausgeblendeter Aufnahmen aus dem gemeinsamen
//! Cache in deren versteckten `.fotosync`-Ordner (wie fotoLib beim Start) und zählt nach,
//! ob im gemeinsamen Cache noch welche liegen. Ausgabe nach stdout.
//!
//! `cargo run --release -p fotocore --example relocate_private`

use std::path::{Path, PathBuf};

fn main() -> anyhow::Result<()> {
    let lib = fotocore::library::Library::open_default()?;
    let n = fotocore::preview::relocate_private(&lib)?;
    println!("verschoben/entfernt: {n}");
    // Nachzählen: gemeinsame Cache-Dateien ausgeblendeter Aufnahmen
    let hidden = fotocore::hidden::group_hidden_sql("f");
    let mut st = lib.conn.prepare(&format!("SELECT f.path FROM files f WHERE {hidden}"))?;
    let files: Vec<PathBuf> = st.query_map([], |r| r.get::<_, String>(0))?.filter_map(|r| r.ok()).map(PathBuf::from).collect();
    let left = files
        .iter()
        .map(|f| fotocore::preview::central_preview_paths(f))
        .filter(|(t, s)| t.is_file() || s.is_file())
        .count();
    let private = files.iter().filter(|f| fotocore::preview::preview_paths(Path::new(f)).0.is_file()).count();
    println!("ausgeblendete Dateien: {}, noch im gemeinsamen Cache: {left}, Vorschau im .fotosync-Ordner: {private}", files.len());
    Ok(())
}
