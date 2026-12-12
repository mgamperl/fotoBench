//! Duplikat-Abschnitte (gleiche Ordner) einer Library-Kopie zählen: Gruppen, zu löschende
//! Kopien und Dateien – zum Nachprüfen der Zahlen in fotoLib.
//! Schreibt Prüfsummen in die angegebene Datei – nur mit einer Kopie benutzen!
//!
//! `cargo run --release -p fotocore --example dups_section -- <kopie.sqlite> <teil des ordners>`

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

use fotocore::library::Library;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur Kopie der library.sqlite");
    let needle = std::env::args().nth(2).unwrap_or_default().to_lowercase();
    let lib = Library::open(std::path::Path::new(&path))?;
    let prefs = fotocore::dups::preferred(&lib)?;
    let groups = fotocore::dups::find(&lib, &AtomicBool::new(false), |_| {})?;
    let mut sections: BTreeMap<String, Vec<&fotocore::dups::DupGroup>> = BTreeMap::new();
    for g in &groups {
        let key = g.folders().iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join("  ·  ");
        if key.to_lowercase().contains(&needle) {
            sections.entry(key).or_default().push(g);
        }
    }
    for (key, gs) in sections {
        let count = |gs: &[&fotocore::dups::DupGroup]| {
            let copies: usize = gs.iter().map(|g| g.removable().count()).sum();
            let files: usize = gs.iter().flat_map(|g| g.removable().map(move |(_, c)| c.files.iter().filter(|f| !g.transfers.iter().any(|t| t.0 == f.0)).count())).sum();
            (copies, files)
        };
        let safe: Vec<_> = gs.iter().copied().filter(|g| g.is_safe(&prefs)).collect();
        let by_size = gs.iter().fold(BTreeMap::new(), |mut m, g| {
            *m.entry(g.copies.len()).or_insert(0) += 1;
            m
        });
        println!("{key}\n  {} Gruppen (Aufnahmen je Gruppe → Anzahl: {by_size:?})", gs.len());
        println!("  alle:    {:?} (Kopien, Dateien)\n  sichere: {} Gruppen, {:?}", count(&gs), safe.len(), count(&safe));
        for g in gs.iter().filter(|g| g.copies.iter().enumerate().any(|(i, c)| i != g.keep && !c.covered)) {
            let k = &g.copies[g.keep];
            println!("  nicht alle löschbar: {}", k.folder.join(&k.stem).display());
        }
    }
    Ok(())
}
