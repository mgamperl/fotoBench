//! Filterfelder „Motiv“ aus der Gesichtererkennung: Porträt, Personen, ohne Personen, Größe
//! des größten Gesichts, Anzahl Gesichter und Kopfdrehung des größten Gesichts (`faces.yaw`,
//! siehe `faces::estimate_yaw`).
//!
//! Eigene Tabellen braucht es nicht: Die Werte entstehen beim Filtern aus `faces`
//! (Rahmen normiert aufs gedrehte Bild, je Aufnahme über `folder` + `stem`) und `face_scans`
//! (welche Datei durchsucht wurde). Nur durchsuchte Dateien liefern einen Wert, damit
//! „ohne Personen“ nicht einfach „noch nicht durchsucht“ heißt.
//!
//! Gezählt werden alle Gesichter außer ignorierten (`state = 'ignored'`): „Ignorieren“ ist
//! in fotoLib für Fehlerkennungen und belanglose Fremde gedacht, also für Gesichter, die
//! das Motiv nicht ausmachen – so hält es auch die Qualitätsmessung (Schärfe am Gesicht).
//! Manuell gezogene und aus XMP gelesene Rahmen zählen mit. Zu welcher Person ein Gesicht
//! gehört, spielt keine Rolle; Namen tauchen hier nie auf.
//!
//! Die Unterabfragen laufen je Datei über den Index `faces_group (folder, stem)`; `face_scans`
//! wird über den Primärschlüssel `path` verknüpft.

use rusqlite::Connection;

use crate::filter;
use crate::tk;

/// Ab diesem Anteil der Bildhöhe gilt das größte Gesicht als Porträt. Gewählt nach der
/// Verteilung in einer echten Library (siehe Commit „Filter: Motiv“): Kopf-und-Schulter-
/// Aufnahmen liegen deutlich darüber, Gruppen- und Ganzkörperfotos darunter.
pub const PORTRAIT_MIN_HEIGHT: f64 = 0.15;

/// Werte des Felds „Motiv“ (stehen in gespeicherten Alben – nie umbenennen, nie übersetzt
/// speichern; angezeigt über `filter::choice_text`).
pub const PORTRAIT: &str = tk!("Porträt");
pub const PEOPLE: &str = tk!("Personen");
pub const NO_PEOPLE: &str = tk!("Ohne Personen");

/// Nur durchsuchte Dateien (Zeile in `face_scans`).
const FROM: &str = "files x JOIN face_scans fs ON fs.path = x.path";

/// Gesichter der Aufnahme von `x`, ohne ignorierte.
macro_rules! faces_of {
    ($agg:literal) => {
        concat!("(SELECT ", $agg, " FROM faces fc WHERE fc.folder = x.folder AND fc.stem = x.stem AND +fc.state <> 'ignored')")
    };
}

/// Keine eigenen Tabellen: `faces` und `face_scans` legt das Library-Schema an; die
/// nachträglichen Spalten (Kopfdrehung) ergänzt [`crate::faces::ensure_columns`].
fn ensure(conn: &Connection) -> rusqlite::Result<()> {
    crate::faces::ensure_columns(conn)
}

/// Filterfelder (Gruppe „Motiv“). Schlüssel nie umbenennen (gespeicherte Alben).
pub static FILTERS: filter::Source = filter::Source {
    ensure,
    fields: &[
        filter::Field {
            key: "subject",
            label: tk!("Motiv"),
            group: filter::GROUP_SUBJECT,
            help: tk!("Porträt (größtes Gesicht ab 15 % der Bildhöhe), Personen (Gesichter, alle kleiner) oder ohne Personen. \
                   Nur Fotos, die die Gesichtererkennung schon durchsucht hat; ignorierte Gesichter zählen nicht"),
            kind: filter::Kind::Choice,
            from: FROM,
            // eine Aggregat-Abfrage ohne GROUP BY liefert immer genau eine Zeile (MAX = NULL ohne Gesichter)
            value: faces_of!("CASE WHEN MAX(fc.h) IS NULL THEN 'Ohne Personen' WHEN MAX(fc.h) >= 0.15 THEN 'Porträt' ELSE 'Personen' END"),
        },
        filter::Field {
            key: "face_size",
            label: tk!("Größtes Gesicht"),
            group: filter::GROUP_SUBJECT,
            help: tk!("Höhe des größten Gesichts im Verhältnis zur Bildhöhe (nur Fotos mit erkannten Gesichtern)"),
            kind: filter::Kind::Range { format: filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
            from: FROM,
            value: faces_of!("MAX(fc.h)"),
        },
        filter::Field {
            key: "face_count",
            label: tk!("Anzahl Gesichter"),
            group: filter::GROUP_SUBJECT,
            help: tk!("Erkannte Gesichter auf dem Foto, ohne ignorierte (0 = durchsucht, keine Personen)"),
            kind: filter::Kind::Range { format: filter::Format::Number { decimals: 0, unit: "" }, log: false, bounds: Some((0.0, 20.0)) },
            from: FROM,
            value: faces_of!("COUNT(*)"),
        },
        filter::Field {
            key: "head_yaw",
            label: tk!("Kopfdrehung"),
            group: filter::GROUP_SUBJECT,
            help: tk!("Wie weit das größte Gesicht zur Seite gedreht ist: 0° = Blick zur Kamera, 90° = Profil. \
                   Grob geschätzt aus Augen, Nase und Mund (etwa ±15°); nur automatisch erkannte Gesichter. \
                   Bei älteren Scans trägt fotoLib den Wert einmalig im Hintergrund nach"),
            kind: filter::Kind::Range { format: filter::Format::Number { decimals: 0, unit: "°" }, log: false, bounds: Some((0.0, 90.0)) },
            from: FROM,
            // Kopfdrehung des größten Gesichts (Fläche, wie die Serien-Rangfolge in `quality`;
            // NULL, wenn dort keine bekannt ist)
            value: "(SELECT fc.yaw FROM faces fc WHERE fc.folder = x.folder AND fc.stem = x.stem AND +fc.state <> 'ignored' ORDER BY fc.w * fc.h DESC LIMIT 1)",
        },
    ],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::Cond;
    use crate::library::Library;
    use rusqlite::params;
    use std::path::Path;

    #[test]
    fn subject_fields() {
        // Schwelle in Hilfe/Doku und SQL gleich
        assert!(FILTERS.fields[0].value.contains(&format!(">= {PORTRAIT_MIN_HEIGHT}")));
        for v in [PORTRAIT, PEOPLE, NO_PEOPLE] {
            assert!(FILTERS.fields[0].value.contains(&format!("'{v}'")));
        }
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let file = |stem: &str, ext: &str, scanned: bool| {
            let path = format!(r"D:\F\{stem}.{ext}");
            lib.conn
                .execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, 'D:\\F', ?2, ?3, 'jpeg', 1, 0)", params![path, stem, ext])
                .unwrap();
            if scanned {
                lib.conn.execute("INSERT INTO face_scans (path, mtime, model, faces) VALUES (?1, 0, 'test', 0)", [&path]).unwrap();
            }
        };
        let face = |stem: &str, h: f64, state: &str, source: &str| {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, state, source) VALUES ('', 'D:\\F', ?1, 0.1, 0.1, ?2, ?2, ?3, ?4)",
                    params![stem, h, state, source],
                )
                .unwrap();
        };
        // A: Porträt (RAF nicht durchsucht, JPG schon – die Aufnahme zählt einmal)
        file("A", "RAF", false);
        file("A", "JPG", true);
        face("A", 0.30, "confirmed", "auto");
        face("A", 0.05, "new", "auto");
        // B: Gruppe, alle Gesichter klein
        file("B", "JPG", true);
        for _ in 0..4 {
            face("B", 0.08, "suggested", "auto");
        }
        // C: durchsucht, keine Gesichter
        file("C", "JPG", true);
        // D: nur ein großes ignoriertes Gesicht (Fehlerkennung) und ein kleines manuelles
        file("D", "JPG", true);
        face("D", 0.50, "ignored", "auto");
        face("D", 0.10, "new", "manual");
        // E: nur ignoriert → ohne Personen
        file("E", "JPG", true);
        face("E", 0.40, "ignored", "auto");
        // N: nicht durchsucht (Gesicht aus XMP, aber ohne Scan) → kein Wert
        file("N", "JPG", false);
        face("N", 0.40, "new", "xmp");

        let stems = |conds: Vec<Cond>| -> String {
            let q = crate::album::Query { conds, ..Default::default() };
            let (cond, args) = q.sql_nsfw(true, false);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems(vec![Cond::one_of("subject", vec![PORTRAIT.into()])]), "A");
        assert_eq!(stems(vec![Cond::one_of("subject", vec![PEOPLE.into()])]), "BD");
        assert_eq!(stems(vec![Cond::one_of("subject", vec![NO_PEOPLE.into()])]), "CE");
        assert_eq!(stems(vec![Cond::one_of("subject", vec![PEOPLE.into(), PORTRAIT.into()])]), "ABD");
        assert_eq!(stems(vec![Cond::range("face_size", Some(0.1), None)]), "AD", "Grenze zählt mit");
        assert_eq!(stems(vec![Cond::range("face_size", None, Some(0.2))]), "BD");
        assert_eq!(stems(vec![Cond::range("face_count", Some(2.0), None)]), "AB");
        assert_eq!(stems(vec![Cond::range("face_count", None, Some(0.0))]), "CE");
        assert_eq!(stems(vec![Cond::range("face_count", Some(1.0), Some(1.0))]), "D");
        assert_eq!(Cond::range("face_size", Some(0.15), None).describe(), "Größtes Gesicht ab 15 %");

        // Kopfdrehung: zählt nur das größte (nicht ignorierte) Gesicht
        lib.conn
            .execute_batch(
                "UPDATE faces SET yaw = 12 WHERE stem = 'A' AND h = 0.30;
                 UPDATE faces SET yaw = 80 WHERE stem = 'A' AND h = 0.05;
                 UPDATE faces SET yaw = 60 WHERE stem = 'B';
                 UPDATE faces SET yaw = 5 WHERE stem = 'D' AND state = 'ignored';",
            )
            .unwrap();
        assert_eq!(stems(vec![Cond::range("head_yaw", None, Some(20.0))]), "A");
        assert_eq!(stems(vec![Cond::range("head_yaw", Some(50.0), None)]), "B");
        assert_eq!(stems(vec![Cond::range("head_yaw", Some(0.0), Some(90.0))]), "AB", "ohne Wert (D: nur manuell) fällt weg");
        assert_eq!(Cond::range("head_yaw", Some(30.0), None).describe(), "Kopfdrehung ab 30°");

        // über die Registry: Felder bekannt, Auswahlwerte je durchsuchter Datei
        for f in FILTERS.fields {
            assert_eq!(filter::field(f.key), Some(f));
        }
        let mut ch = filter::field("subject").unwrap().choices(&lib.conn, 10).unwrap();
        ch.sort();
        assert_eq!(ch, vec![(NO_PEOPLE.to_string(), 2), (PEOPLE.to_string(), 2), (PORTRAIT.to_string(), 1)]);
    }
}
