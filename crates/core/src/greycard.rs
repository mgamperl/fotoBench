//! Greycard-Sidecars (`.gcd`) lesen – nie schreiben.
//!
//! Greycard (RAW-Editor, <https://github.com/jessolmstead/greycard>, GPL-3.0) hält Bearbeitung
//! und Bewertung je Bilddatei in `<datei>.gcd` (JSON) neben dem Bild, mit der Einstellung
//! „Edits go: Hidden folder“ in `.greycard/<datei>.gcd`. Bewertung, Flag, Farbe und
//! Stichwörter stehen unter `meta`:
//!
//! ```json
//! {"floors": {...}, "meta": {"rating": 3, "flag": "pick", "label": "red",
//!   "keywords": ["Urlaub", "Erika"], "title": "", "caption": ""}, "saved": 1765000000}
//! ```
//!
//! `flag` ist `none` | `pick` | `reject`, `label` `none` | `red` | `yellow` | `green` | `blue` |
//! `purple` (Quelle: `crates/greycard-edit/src/meta.rs`). Greycard liest seine Felder
//! „locker“ (falsche Typen = Standardwert); das tun wir auch. Ein Stichwort `toDelete`
//! (aus unserer XMP übernommen) gilt wie in XMP als „zu löschen“.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::xmp::{Labels, Pick, TO_DELETE};

/// Ordner für versteckte Sidecars (Greycard `SIDECAR_FOLDER`).
pub const HIDDEN_FOLDER: &str = ".greycard";

/// Mögliche `.gcd` einer Datei: `<name>.gcd` und `.greycard/<name>.gcd`.
pub fn gcd_candidates(file: &Path) -> [PathBuf; 2] {
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let dir = file.parent().unwrap_or(Path::new(""));
    [dir.join(format!("{name}.gcd")), dir.join(HIDDEN_FOLDER).join(format!("{name}.gcd"))]
}

/// Vorhandene `.gcd` einer Aufnahme `<ordner>\<stem>.<ext>`.
pub fn existing_gcd(folder: &Path, stem: &str, exts: &[String]) -> Vec<PathBuf> {
    exts.iter()
        .flat_map(|e| gcd_candidates(&folder.join(format!("{stem}.{e}"))))
        .filter(|p| p.is_file())
        .collect()
}

/// Bewertung und Stichwörter aus einer Greycard-Sidecar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcdMeta {
    pub labels: Labels,
    /// Farbmarkierung (`red` …), `None` ohne
    pub label: Option<String>,
    /// Stichwörter ohne `toDelete`
    pub keywords: Vec<String>,
}

pub fn read_gcd(json: &str) -> Result<GcdMeta> {
    let v: Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).context("Greycard-Sidecar ist kein JSON")?;
    let meta = v.get("meta").filter(|m| m.is_object()).cloned().unwrap_or(Value::Null);
    let rating = match meta.get("rating") {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    let word = |k: &str| meta.get(k).and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
    let pick = match word("flag").as_deref() {
        Some("pick") => Pick::Accepted,
        Some("reject") => Pick::Rejected,
        _ => Pick::None,
    };
    let label = word("label").filter(|l| ["red", "yellow", "green", "blue", "purple"].contains(&l.as_str()));
    let mut keywords: Vec<String> = Vec::new();
    let mut to_delete = false;
    if let Some(list) = meta.get("keywords").and_then(Value::as_array) {
        for k in list.iter().filter_map(Value::as_str).map(str::trim).filter(|k| !k.is_empty()) {
            if k.eq_ignore_ascii_case(TO_DELETE) {
                to_delete = true;
            } else if !keywords.iter().any(|o| o.eq_ignore_ascii_case(k)) {
                keywords.push(k.to_string());
            }
        }
    }
    Ok(GcdMeta {
        labels: Labels { rating: rating.round().clamp(0.0, 5.0) as u8, pick, to_delete },
        label,
        keywords,
    })
}

pub fn read_gcd_file(path: &Path) -> Result<GcdMeta> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{} lesen", path.display()))?;
    read_gcd(&text).with_context(|| path.display().to_string())
}

/// Ist `path` eine Greycard-Sidecar?
pub fn is_gcd(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gcd"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wie Greycard es schreibt (Schlüssel aus `SidecarOut`, Werte aus `meta.rs`).
    const GCD: &str = r#"{
  "floors": {"read": 3, "write": 3},
  "version": 3,
  "light": {"exposure": 0.35},
  "history": [{"name": "Exposure"}],
  "meta": {
    "rating": 4,
    "flag": "pick",
    "label": "red",
    "keywords": ["Urlaub", "Erika", "toDelete", "urlaub"],
    "title": "",
    "caption": ""
  },
  "xmp": {"file": "DSCF0001.RAF.xmp", "len": 812, "hash": "0123456789abcdef", "place": true},
  "saved": 1765000000
}"#;

    #[test]
    fn reads_meta() {
        let m = read_gcd(GCD).unwrap();
        assert_eq!(m.labels, Labels { rating: 4, pick: Pick::Accepted, to_delete: true });
        assert_eq!(m.label.as_deref(), Some("red"));
        assert_eq!(m.keywords, ["Urlaub", "Erika"]);
    }

    #[test]
    fn reads_loosely() {
        // ohne meta (nur Bearbeitung): nichts bewertet
        assert_eq!(read_gcd(r#"{"version":3,"light":{"exposure":0.5}}"#).unwrap(), GcdMeta::default());
        // falsche Typen und Werte zählen als Standard, Rating wird begrenzt
        let m = read_gcd(r#"{"meta":{"rating":"9","flag":"Reject","label":"grey","keywords":"x"}}"#).unwrap();
        assert_eq!(m.labels, Labels { rating: 5, pick: Pick::Rejected, to_delete: false });
        assert_eq!(m.label, None);
        assert!(m.keywords.is_empty());
        assert!(read_gcd("kein json").is_err());
    }

    #[test]
    fn finds_visible_and_hidden() {
        let dir = std::env::temp_dir().join(format!("fotocore-gcd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(HIDDEN_FOLDER)).unwrap();
        std::fs::write(dir.join("A.RAF.gcd"), GCD).unwrap();
        std::fs::write(dir.join(HIDDEN_FOLDER).join("A.JPG.gcd"), "{}").unwrap();
        let exts = vec!["RAF".to_string(), "JPG".to_string()];
        let found = existing_gcd(&dir, "A", &exts);
        assert_eq!(found, vec![dir.join("A.RAF.gcd"), dir.join(HIDDEN_FOLDER).join("A.JPG.gcd")]);
        assert!(existing_gcd(&dir, "B", &exts).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
