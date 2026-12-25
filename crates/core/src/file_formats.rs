//! Filterfelder „Dateiformat“: Welche Dateien gehören zu einer Aufnahme – RAW (RAF, NEF …),
//! JPG, HEIF? So findet man Aufnahmen, denen das RAW oder das JPG fehlt.
//!
//! Eigene Tabellen braucht es nicht, die Werte stehen in `files.kind`. Verglichen wird je
//! Aufnahme (Ordner + Dateiname ohne Endung); liegt das RAW in einem anderen Ordner, gilt es
//! hier als fehlend. Videos sind eigene Aufnahmen und haben keinen Wert: „JPG fehlt“ zeigt sie
//! nicht.

use crate::filter::{Field, GROUP_FILES, Kind, Source};
use crate::tk;

/// 1/0: Gibt es zur Aufnahme von `x` eine Datei dieser Art?
macro_rules! has {
    ($kind:literal) => {
        concat!("CASE WHEN x.kind <> 'video' THEN EXISTS (SELECT 1 FROM files k WHERE k.folder = x.folder AND k.stem = x.stem AND k.kind = '", $kind, "') END")
    };
}

const fn format(key: &'static str, label: &'static str, help: &'static str, value: &'static str) -> Field {
    Field { key, label, group: GROUP_FILES, help, kind: Kind::Bool { yes: tk!("vorhanden"), no: tk!("fehlt") }, from: "files x", value }
}

/// Filterfelder (Schlüssel nie umbenennen: gespeicherte Alben).
pub static FILTERS: Source = Source {
    ensure: |_| Ok(()),
    fields: &[
        format("has_raw", tk!("RAW"), tk!("Gehört zur Aufnahme eine RAW-Datei (RAF, NEF, CR3 …)?"), has!("raw")),
        format("has_jpg", tk!("JPG"), tk!("Gehört zur Aufnahme eine JPG-Datei?"), has!("jpeg")),
        format("has_heif", tk!("HEIF"), tk!("Gehört zur Aufnahme eine HEIF-Datei (HIF, HEIC)?"), has!("heif")),
    ],
};

#[cfg(test)]
mod tests {
    use crate::filter::Cond;
    use crate::library::Library;
    use std::path::Path;

    #[test]
    fn finds_missing_and_existing_formats() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        for (folder, stem, kind) in [
            ("a", "beide", "raw"),
            ("a", "beide", "jpeg"),
            ("a", "nur_raw", "raw"),
            ("a", "nur_jpg", "jpeg"),
            ("a", "heif", "heif"),
            ("a", "heif", "raw"),
            ("a", "bild", "png"),
            ("a", "film", "video"),
            // gleicher Name in einem anderen Ordner ist eine andere Aufnahme
            ("b", "nur_raw", "jpeg"),
        ] {
            let folder = format!(r"C:\Fotos\{folder}");
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1 || '\\' || ?2 || '.' || ?3, ?1, ?2, ?3, ?3, 1, 0)",
                    [&folder, stem, kind],
                )
                .unwrap();
        }
        let find = |conds: &[Cond]| -> Vec<String> {
            let mut args = Vec::new();
            let sql = crate::filter::sql_all(conds, &mut args).join(" AND ");
            let mut st = lib.conn.prepare(&format!("SELECT DISTINCT substr(f.folder, -1) || '/' || f.stem FROM files f WHERE {sql} ORDER BY 1")).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(find(&[Cond::is("has_raw", true)]), ["a/beide", "a/heif", "a/nur_raw"]);
        assert_eq!(find(&[Cond::is("has_raw", false)]), ["a/bild", "a/nur_jpg", "b/nur_raw"], "Videos nicht");
        assert_eq!(find(&[Cond::is("has_jpg", true)]), ["a/beide", "a/nur_jpg", "b/nur_raw"]);
        assert_eq!(find(&[Cond::is("has_jpg", false)]), ["a/bild", "a/heif", "a/nur_raw"]);
        assert_eq!(find(&[Cond::is("has_raw", true), Cond::is("has_jpg", true)]), ["a/beide"]);
        assert_eq!(find(&[Cond::is("has_raw", true), Cond::is("has_jpg", false), Cond::is("has_heif", false)]), ["a/nur_raw"]);
    }
}
