//! Bettet Hilfe-Seiten und Übersetzungstabellen ein, ohne sie einzeln aufzählen zu müssen.
//!
//! * `help_files.rs`: alle Dateien unter `help/` (auch `help/en/`, das parallel wächst) als
//!   `(Pfad mit '/', include_bytes!)` – fehlende englische Seiten brechen so den Bau nicht.
//! * `i18n_tables.rs`: alle `i18n/*.tsv` als `(Name, include_str!)`; je Bereich eine Tabelle,
//!   damit mehrere Leute gleichzeitig übersetzen können.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        // Versteckte Dateien und Arbeitsnotizen (z. B. help/en/GLOSSARY.md) nicht ausliefern
        if name.starts_with('.') || name.ends_with(".md") {
            continue;
        }
        if p.is_dir() {
            collect(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            out.push((rel, p.clone()));
        }
    }
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    let help = root.join("help");
    println!("cargo:rerun-if-changed={}", help.display());
    let mut files = Vec::new();
    collect(&help, &help, &mut files);
    files.sort();
    let mut code = String::from("const FILES: &[(&str, &[u8])] = &[\n");
    for (rel, p) in &files {
        let _ = writeln!(code, "    ({rel:?}, include_bytes!({:?})),", p.to_string_lossy());
    }
    code.push_str("];\n");
    std::fs::write(out.join("help_files.rs"), code).expect("help_files.rs schreiben");

    let i18n = root.join("i18n");
    println!("cargo:rerun-if-changed={}", i18n.display());
    let mut tables = Vec::new();
    collect(&i18n, &i18n, &mut tables);
    tables.retain(|(rel, _)| rel.ends_with(".tsv"));
    tables.sort();
    let mut code = String::from("const TABLES: &[(&str, &str)] = &[\n");
    for (rel, p) in &tables {
        let _ = writeln!(code, "    ({rel:?}, include_str!({:?})),", p.to_string_lossy());
    }
    code.push_str("];\n");
    std::fs::write(out.join("i18n_tables.rs"), code).expect("i18n_tables.rs schreiben");
}
