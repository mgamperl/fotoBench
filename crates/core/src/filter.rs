//! Filtergerüst: filterbare Werte einer Aufnahme („Felder“) und kombinierbare Bedingungen.
//!
//! Ein **Feld** ([`Field`]) beschreibt einen Wert, nach dem sich Aufnahmen filtern lassen –
//! Blende, Belichtungszeit, Objektiv, Blitz, später Schärfe, Rauschen, KI-Qualität … Es legt
//! fest, wie der Wert heißt, welchen Typ er hat ([`Kind`]: Zahlenbereich, Auswahl aus
//! vorhandenen Werten, Ja/Nein) und wo er in der Library steht (SQL-Ausdruck samt Tabellen).
//!
//! Eine **Bedingung** ([`Cond`]) verweist über den Feldschlüssel auf ein Feld. Mehrere
//! Bedingungen gelten zusammen (UND). Sie sind serialisierbar (JSON) und stehen in
//! [`crate::album::Query::conds`] – damit nutzen Suche, dynamische Alben, die Filterleiste in
//! fotoLib und die MCP-Werkzeuge dieselben Bedingungen.
//!
//! Die Werte liegen pro Datei oder pro Aufnahme in eigenen Tabellen; eine Aufnahme passt, wenn
//! **irgendeine** ihrer Dateien die Bedingung erfüllt (RAF + JPG: meist dieselben EXIF-Daten).
//! Aufnahmen ohne Wert (noch nicht ausgelesen, Video, kein EXIF) passen zu keiner Bedingung
//! auf dieses Feld.
//!
//! ## Ein Feld hinzufügen
//!
//! 1. Werte in einer eigenen Tabelle ablegen (`CREATE TABLE IF NOT EXISTS`, Schlüssel `path`
//!    wie `files.path` oder `folder` + `stem` der Aufnahme). Die Tabelle ist reiner Index und
//!    muss sich aus den Dateien neu berechnen lassen.
//! 2. Im eigenen Modul eine [`Source`] anlegen: Funktion zum Anlegen der Tabelle und eine
//!    Liste von [`Field`]s. `from` enthält immer die Dateizeile als `files x` (Werte pro
//!    Aufnahme: `files x JOIN t ON t.folder = x.folder AND t.stem = x.stem`). Beispiel (Werte pro Datei, Tabelle `quality` mit Spalte `noise`):
//!    ```ignore
//!    pub static FILTERS: filter::Source = filter::Source {
//!        ensure: ensure_table,
//!        fields: &[filter::Field {
//!            key: "noise",                       // dauerhaft: steht in gespeicherten Alben
//!            label: "Rauschen",
//!            group: filter::GROUP_QUALITY,
//!            help: "Bildrauschen (0 = sauber, 100 = stark verrauscht)",
//!            kind: filter::Kind::Range { format: filter::Format::Number { decimals: 0, unit: "" }, log: false, bounds: Some((0.0, 100.0)) },
//!            from: "files x JOIN quality q ON q.path = x.path",
//!            value: "q.noise",
//!        }],
//!    };
//!    ```
//! 3. Die Quelle in [`SOURCES`] eintragen (eine Zeile). Code außerhalb von `fotocore` ruft
//!    stattdessen beim Programmstart [`register`] auf.
//!
//! Damit erscheint das Feld automatisch in der Filterleiste von fotoLib (Gruppe = Abschnitt im
//! Menü), in `describe` der Suche, in dynamischen Alben und im MCP-Werkzeug `search_photos`
//! (`filters`, Liste über `list_filter_fields`).
//!
//! Feldschlüssel nie umbenennen: gespeicherte Alben verweisen darauf. Bedingungen auf
//! unbekannte Felder (z. B. Feld eines neueren Programmstands) werden übergangen.
//!
//! ## Sprache
//!
//! `label`, `group`, `help` und die Ja/Nein-Beschriftungen sind deutsche Übersetzungsschlüssel
//! (mit `tk!` markiert) und bleiben im MCP deutsch. Die Oberfläche zeigt sie über
//! [`Field::title`], [`Field::help_text`], [`group_title`] bzw. `i18n::t`. Auswahlwerte aus
//! der Datenbank (Belichtungsprogramm, Motiv, Szene) bleiben deutsch gespeichert; angezeigt
//! werden sie mit [`choice_text`]. [`Cond::describe`] und [`Field::format`] liefern schon die
//! eingestellte Sprache.

use std::sync::RwLock;

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{tk, tr};

/// Gruppen (Abschnitte in Menü und Hilfe).
pub const GROUP_SHOOTING: &str = tk!("Aufnahmedaten");
pub const GROUP_FILES: &str = tk!("Dateiformat");
pub const GROUP_QUALITY: &str = tk!("Bildqualität");
pub const GROUP_SHARPNESS: &str = tk!("Schärfe");
pub const GROUP_EXPOSURE: &str = tk!("Belichtung & Rauschen");
pub const GROUP_SERIES: &str = tk!("Serien");
pub const GROUP_SUBJECT: &str = tk!("Motiv");

/// Name einer Gruppe in der Oberflächensprache.
pub fn group_title(group: &'static str) -> &'static str {
    crate::i18n::t(group)
}

/// Auswahlwert (Kamera, Objektiv, Belichtungsprogramm, Motiv, Szene …) für die Anzeige:
/// gespeichert bleibt er deutsch, bekannte Werte erscheinen übersetzt.
pub fn choice_text(value: &str) -> &str {
    crate::i18n::t(value)
}

/// Verknüpfung „Datei `x` (Zeile aus `files`) gehört zur Aufnahme `f`“.
pub const SAME_FILE: &str = "x.folder = f.folder AND x.stem = f.stem";

/// Darstellung eines Zahlenwerts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Format {
    /// Zahl mit höchstens `decimals` Nachkommastellen und Einheit („35 mm“)
    Number { decimals: u8, unit: &'static str },
    /// Belichtungszeit in Sekunden („1/250 s“, „2 s“)
    Shutter,
    /// Blendenzahl („f/2,8“)
    Aperture,
    /// Lichtwert mit Vorzeichen („+0,7 EV“)
    Ev,
    /// Anteil 0..1 als Prozent („42 %“)
    Percent,
}

/// Typ eines Felds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// Zahlenbereich. `log`: Regler logarithmisch (Zeit, ISO); `bounds`: feste Grenzen für
    /// den Regler (sonst Minimum/Maximum der vorhandenen Werte).
    Range { format: Format, log: bool, bounds: Option<(f64, f64)> },
    /// Auswahl aus den vorhandenen Texten (Kamera, Objektiv …)
    Choice,
    /// Ja/Nein (Wert 1/0); Beschriftungen der beiden Zustände
    Bool { yes: &'static str, no: &'static str },
}

/// Ein filterbarer Wert (siehe Modul-Doku „Ein Feld hinzufügen“).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    /// Dauerhafter Schlüssel (ASCII, steht in gespeicherten Filtern)
    pub key: &'static str,
    pub label: &'static str,
    /// Abschnitt, z. B. [`GROUP_SHOOTING`] oder [`GROUP_QUALITY`]
    pub group: &'static str,
    /// Erklärung für Tooltip und MCP
    pub help: &'static str,
    pub kind: Kind,
    /// Tabellen nach `FROM`: immer mit der Dateizeile `files x` (darüber die Verknüpfung zur
    /// Aufnahme und das Weglassen ausgeblendeter Ordner), weitere Aliase frei, nicht `f`
    pub from: &'static str,
    /// SQL-Ausdruck des Werts
    pub value: &'static str,
}

/// Eine Gruppe von Feldern samt Tabellen, aus einem Modul.
#[derive(Debug)]
pub struct Source {
    /// Legt die Tabellen an (`CREATE TABLE IF NOT EXISTS`), aufgerufen in `Library::open`
    pub ensure: fn(&Connection) -> rusqlite::Result<()>,
    pub fields: &'static [Field],
}

/// Feste Quellen in `fotocore`. **Erweiterungsstelle:** neue Quellen hier eintragen.
pub static SOURCES: &[&Source] = &[&crate::exif_values::FILTERS, &crate::file_formats::FILTERS, &crate::quality::FILTERS, &crate::quality_ai::FILTERS, &crate::motif::FILTERS];

/// Zur Laufzeit registrierte Quellen (Code außerhalb von `fotocore`).
static REGISTERED: RwLock<Vec<&'static Source>> = RwLock::new(Vec::new());

/// Meldet eine Quelle zur Laufzeit an (vor dem ersten `Library::open`, damit ihre Tabellen
/// angelegt werden). Doppelte Anmeldung wird ignoriert.
pub fn register(src: &'static Source) {
    if let Ok(mut v) = REGISTERED.write()
        && !v.iter().any(|s| std::ptr::eq(*s, src))
    {
        v.push(src);
    }
}

fn sources() -> Vec<&'static Source> {
    let mut v: Vec<&'static Source> = SOURCES.to_vec();
    if let Ok(r) = REGISTERED.read() {
        v.extend(r.iter().copied());
    }
    v
}

/// Alle Felder in Reihenfolge (feste zuerst, dann registrierte).
pub fn fields() -> Vec<&'static Field> {
    sources().into_iter().flat_map(|s| s.fields.iter()).collect()
}

/// Feld zum Schlüssel (Groß-/Kleinschreibung egal).
pub fn field(key: &str) -> Option<&'static Field> {
    fields().into_iter().find(|f| f.key.eq_ignore_ascii_case(key.trim()))
}

/// Legt die Tabellen aller Quellen an (aus `Library::open`).
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    for s in sources() {
        (s.ensure)(conn)?;
    }
    Ok(())
}

/// Eine Bedingung auf ein Feld. Welche Angaben zählen, hängt vom Feldtyp ab:
/// Zahlenbereich `min`/`max` (einschließlich, eine Seite darf fehlen), Auswahl `values`
/// (eine davon), Ja/Nein `is`. `not` kehrt die Bedingung um (Fotos, auf die sie nicht
/// zutrifft – auch solche ohne Wert, z. B. ohne Objektivangabe). Flach gehalten, damit JSON aus MCP und Alben gleich aussieht:
/// `{"field":"aperture","min":1.4,"max":2.8}`, `{"field":"lens","values":["XF33mmF1.4"]}`,
/// `{"field":"flash","is":true}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cond {
    pub field: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is: Option<bool>,
    #[serde(skip_serializing_if = "is_false")]
    pub not: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

// Zahlen in Bedingungen sind nie NaN (`Cond::range` und `normalized` sortieren sie aus)
impl Eq for Cond {}

impl Cond {
    pub fn range(field: &str, min: Option<f64>, max: Option<f64>) -> Cond {
        Cond { field: field.into(), min: min.filter(|v| v.is_finite()), max: max.filter(|v| v.is_finite()), ..Cond::default() }
    }
    pub fn one_of(field: &str, values: Vec<String>) -> Cond {
        Cond { field: field.into(), values, ..Cond::default() }
    }
    pub fn is(field: &str, value: bool) -> Cond {
        Cond { field: field.into(), is: Some(value), ..Cond::default() }
    }

    pub fn field(&self) -> Option<&'static Field> {
        field(&self.field)
    }

    /// Bereinigt (Grenzen vertauscht, leere Werte, NaN); `None` = filtert nichts.
    pub fn normalized(&self) -> Option<Cond> {
        let f = self.field()?;
        let mut c = Cond { field: f.key.to_string(), not: self.not, ..Cond::default() };
        match f.kind {
            Kind::Range { .. } => {
                let (mut lo, mut hi) = (self.min.filter(|v| v.is_finite()), self.max.filter(|v| v.is_finite()));
                if let (Some(a), Some(b)) = (lo, hi)
                    && a > b
                {
                    (lo, hi) = (Some(b), Some(a));
                }
                if lo.is_none() && hi.is_none() {
                    return None;
                }
                (c.min, c.max) = (lo, hi);
            }
            Kind::Choice => {
                for v in self.values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
                    if !c.values.iter().any(|x| x.eq_ignore_ascii_case(v)) {
                        c.values.push(v.to_string());
                    }
                }
                if c.values.is_empty() {
                    return None;
                }
            }
            Kind::Bool { .. } => c.is = Some(self.is?),
        }
        Some(c)
    }

    /// SQL-Bedingung für die Zeile `f` (mit `?`-Platzhaltern, Parameter in `args`).
    /// `None` = filtert nichts (unbekanntes Feld, leere Bedingung).
    pub fn sql(&self, args: &mut Vec<String>) -> Option<String> {
        let c = self.normalized()?;
        let f = c.field()?;
        let v = f.value;
        let test = match f.kind {
            Kind::Range { .. } => {
                // Zahlen direkt einsetzen (f64-Darstellung ist immer ein gültiges SQL-Literal) –
                // als Text-Parameter würde SQLite bei Ausdrücken ohne Typ als Text vergleichen.
                // Kleiner Spielraum, damit 1/250 aus EXIF und aus der Eingabe sicher gleich sind
                let mut parts = Vec::new();
                if let Some(lo) = c.min {
                    parts.push(format!("{v} >= {}", lit(lo - slack(lo))));
                }
                if let Some(hi) = c.max {
                    parts.push(format!("{v} <= {}", lit(hi + slack(hi))));
                }
                format!("{v} IS NOT NULL AND {}", parts.join(" AND "))
            }
            Kind::Choice => {
                let ors: Vec<&str> = c.values.iter().map(|_| "? COLLATE NOCASE").collect();
                args.extend(c.values.iter().cloned());
                format!("{v} IN ({})", ors.join(", "))
            }
            Kind::Bool { .. } => format!("{v} = {}", if c.is == Some(true) { 1 } else { 0 }),
        };
        let not = if c.not { "NOT " } else { "" };
        Some(format!("{not}EXISTS (SELECT 1 FROM {} WHERE {SAME_FILE} AND {test})", f.from))
    }

    /// Kurzbeschreibung für Chips und Titel, z. B. „Blende f/1,4 – f/2,8“ (in der
    /// Oberflächensprache).
    pub fn describe(&self) -> String {
        let Some(c) = self.normalized() else { return self.field.clone() };
        let Some(f) = c.field() else { return self.field.clone() };
        let label = f.title();
        let text = match f.kind {
            Kind::Range { .. } => match (c.min, c.max) {
                (Some(a), Some(b)) if f.format(a) == f.format(b) => format!("{label} {}", f.format(a)),
                (Some(a), Some(b)) => format!("{label} {} – {}", f.format(a), f.format(b)),
                (Some(a), None) => tr!("{label} ab {value}", label, value = f.format(a)),
                (None, Some(b)) => tr!("{label} bis {value}", label, value = f.format(b)),
                (None, None) => label.to_string(),
            },
            Kind::Choice => format!("{label}: {}", c.values.iter().map(|v| choice_text(v)).collect::<Vec<_>>().join(", ")),
            Kind::Bool { yes, no } => format!("{label}: {}", crate::i18n::t(if c.is == Some(true) { yes } else { no })),
        };
        if c.not { tr!("nicht {what}", what = text) } else { text }
    }
}

/// Toleranz für Gleitkomma-Vergleiche.
fn slack(v: f64) -> f64 {
    v.abs() * 1e-6 + 1e-9
}

fn lit(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') || s.contains("inf") || s.contains("NaN") { s } else { format!("{s}.0") }
}

/// SQL-Bedingungen mehrerer Bedingungen (UND); leere/unbekannte fallen weg.
pub fn sql_all(conds: &[Cond], args: &mut Vec<String>) -> Vec<String> {
    conds.iter().filter_map(|c| c.sql(args)).collect()
}

/// Zahl mit höchstens `dec` Nachkommastellen, ohne „,0“; Dezimalzeichen der
/// Oberflächensprache („2,8“ bzw. „2.8“).
pub fn num(v: f64, dec: usize) -> String {
    num_sep(v, dec, crate::i18n::decimal_sep(crate::i18n::lang()))
}

fn num_sep(v: f64, dec: usize, sep: char) -> String {
    let s = format!("{v:.dec$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    let s = if s == "-0" { "0".to_string() } else { s };
    if sep == '.' { s } else { s.replace('.', &sep.to_string()) }
}

/// Belichtungszeit: „1/250 s“ unter einer halben Sekunde, sonst „0,5 s“, „2 s“.
pub fn shutter_text(t: f64) -> String {
    if t > 0.0 && t < 0.5 {
        format!("1/{} s", (1.0 / t).round() as u64)
    } else {
        format!("{} s", num(t, 1))
    }
}

impl Field {
    /// Name in der Oberflächensprache (`label` bleibt der deutsche Schlüssel, z. B. im MCP).
    pub fn title(&self) -> &'static str {
        crate::i18n::t(self.label)
    }

    /// Erklärung (Tooltip) in der Oberflächensprache.
    pub fn help_text(&self) -> &'static str {
        crate::i18n::t(self.help)
    }

    /// Wert für die Anzeige (in der Oberflächensprache).
    pub fn format(&self, v: f64) -> String {
        match self.kind {
            Kind::Range { format, .. } => match format {
                Format::Number { decimals, unit } => {
                    let n = num(v, decimals as usize);
                    // Grad ohne Leerzeichen („12°“), sonst mit („35 mm“)
                    if unit.is_empty() || unit == "°" { format!("{n}{unit}") } else { format!("{n} {unit}") }
                }
                Format::Shutter => shutter_text(v),
                Format::Aperture => format!("f/{}", num(v, 1)),
                Format::Ev => {
                    if v.abs() < 0.05 {
                        "0 EV".into()
                    } else {
                        format!("{}{} EV", if v > 0.0 { "+" } else { "−" }, num(v.abs(), 1))
                    }
                }
                Format::Percent => format!("{} %", num(v * 100.0, 0)),
            },
            Kind::Bool { yes, no } => crate::i18n::t(if v != 0.0 { yes } else { no }).to_string(),
            Kind::Choice => num(v, 2),
        }
    }

    /// Liest eine Eingabe wie „1/250“, „f/2.8“, „2,8“, „+0,7 EV“, „35 mm“, „42 %“.
    pub fn parse(&self, s: &str) -> Option<f64> {
        let t = s.trim().replace('−', "-").replace(',', ".");
        let t = t.trim_start_matches(['f', 'F']).trim_start_matches('/').trim();
        let t = t.trim_end_matches(|c: char| c.is_alphabetic() || c == '%' || c.is_whitespace());
        let v = if let Some((a, b)) = t.split_once('/') {
            let (a, b): (f64, f64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
            if b == 0.0 {
                return None;
            }
            a / b
        } else {
            t.trim().trim_start_matches('+').parse::<f64>().ok()?
        };
        let v = match self.kind {
            Kind::Range { format: Format::Percent, .. } if s.contains('%') || v > 1.0 => v / 100.0,
            _ => v,
        };
        v.is_finite().then_some(v)
    }

    /// Kleinster und größter vorhandener Wert (für Regler), bei festen Grenzen diese.
    pub fn bounds(&self, conn: &Connection) -> Result<Option<(f64, f64)>> {
        if let Kind::Range { bounds: Some(b), .. } = self.kind {
            return Ok(Some(b));
        }
        let sql = format!(
            "SELECT MIN({v}), MAX({v}) FROM {} WHERE {v} IS NOT NULL AND {}",
            self.from,
            crate::hidden::visible_sql("x"),
            v = self.value
        );
        let r: (Option<f64>, Option<f64>) = conn.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(match r {
            (Some(a), Some(b)) => Some((a, b)),
            _ => None,
        })
    }

    /// Vorhandene Werte mit Anzahl Dateien (ohne ausgeblendete Ordner), häufigste zuerst (für Auswahllisten).
    pub fn choices(&self, conn: &Connection, limit: usize) -> Result<Vec<(String, i64)>> {
        let sql = format!(
            "SELECT {v} AS w, COUNT(*) AS n FROM {} WHERE w IS NOT NULL AND w <> '' AND {}
             GROUP BY w COLLATE NOCASE ORDER BY n DESC, w LIMIT ?1",
            self.from,
            crate::hidden::visible_sql("x"),
            v = self.value
        );
        let mut st = conn.prepare(&sql)?;
        let rows = st.query_map([limit as i64], |r| {
            let v: rusqlite::types::Value = r.get(0)?;
            let s = match v {
                rusqlite::types::Value::Text(s) => s,
                rusqlite::types::Value::Integer(i) => i.to_string(),
                // Wert wird ggf. gespeichert (Bedingung): unabhängig von der Sprache
                rusqlite::types::Value::Real(f) => num_sep(f, 2, ','),
                _ => String::new(),
            };
            Ok((s, r.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// Kurzbeschreibung mehrerer Bedingungen.
pub fn describe_all(conds: &[Cond]) -> Vec<String> {
    conds.iter().filter(|c| c.normalized().is_some()).map(|c| c.describe()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use rusqlite::params;
    use std::path::Path;

    fn ensure_test(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS test_q (folder TEXT NOT NULL COLLATE NOCASE, stem TEXT NOT NULL COLLATE NOCASE, score REAL, PRIMARY KEY (folder, stem));")
    }

    static TEST_SOURCE: Source = Source {
        ensure: ensure_test,
        fields: &[Field {
            key: "test_score",
            label: "Testwert",
            group: GROUP_QUALITY,
            help: "nur für Tests",
            kind: Kind::Range { format: Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
            from: "files x JOIN test_q q ON q.folder = x.folder AND q.stem = x.stem",
            value: "q.score",
        }],
    };

    #[test]
    fn registry_conditions_and_json() {
        register(&TEST_SOURCE);
        register(&TEST_SOURCE);
        assert_eq!(fields().iter().filter(|f| f.key == "test_score").count(), 1);
        let lib = Library::open(Path::new(":memory:")).unwrap();
        ensure_tables(&lib.conn).unwrap();
        for (i, (stem, ap, shutter, lens, flash, score)) in [
            ("A", 1.4, 1.0 / 250.0, "XF33mmF1.4 R LM WR", 0, 0.9),
            ("B", 2.8, 1.0 / 30.0, "XF56mmF1.2 R", 1, 0.4),
            ("C", 8.0, 2.0, "XF33mmF1.4 R LM WR", 0, 0.1),
        ]
        .into_iter()
        .enumerate()
        {
            let path = format!(r"D:\F\{stem}.JPG");
            lib.conn
                .execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, 'D:\\F', ?2, 'JPG', 'jpeg', 1, ?3)", params![path, stem, i as i64])
                .unwrap();
            lib.conn
                .execute(
                    "INSERT INTO exif_values (path, mtime, aperture, shutter_s, lens, flash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![path, i as i64, ap, shutter, lens, flash],
                )
                .unwrap();
            lib.conn.execute("INSERT INTO test_q (folder, stem, score) VALUES ('D:\\F', ?1, ?2)", params![stem, score]).unwrap();
        }
        // Video ohne EXIF-Werte: passt zu keiner Bedingung
        lib.conn.execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES ('D:\\F\\V.MP4', 'D:\\F', 'V', 'MP4', 'video', 1, 0)", []).unwrap();
        let stems = |conds: Vec<Cond>| -> String {
            let q = crate::album::Query { conds, ..Default::default() };
            let (cond, args) = q.sql_nsfw(true, false);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems(vec![]), "ABCV");
        assert_eq!(stems(vec![Cond::range("aperture", Some(1.4), Some(2.8))]), "AB");
        assert_eq!(stems(vec![Cond::range("aperture", Some(2.8), Some(1.4))]), "AB", "Grenzen vertauscht");
        let ap = field("aperture").unwrap();
        assert_eq!(stems(vec![Cond::range("shutter", ap.parse("1/250"), ap.parse("1/30"))]), "AB", "1/250 genau getroffen");
        assert_eq!(stems(vec![Cond::range("shutter", Some(1.0), None)]), "C");
        assert_eq!(stems(vec![Cond::one_of("lens", vec!["xf33mmf1.4 r lm wr".into()])]), "AC");
        assert_eq!(stems(vec![Cond::is("flash", true)]), "B");
        assert_eq!(stems(vec![Cond::is("flash", false)]), "AC");
        // UND
        assert_eq!(stems(vec![Cond::one_of("lens", vec!["XF33mmF1.4 R LM WR".into()]), Cond::range("aperture", None, Some(2.0))]), "A");
        // Auswahl: eines der Objektive
        assert_eq!(stems(vec![Cond::one_of("lens", vec!["XF33mmF1.4 R LM WR".into(), "XF56mmF1.2 R".into()])]), "ABC");
        // nicht: auch Aufnahmen ohne Wert (Video) passen
        let not = |mut c: Cond| {
            c.not = true;
            c
        };
        assert_eq!(stems(vec![not(Cond::one_of("lens", vec!["XF56mmF1.2 R".into()]))]), "ACV");
        assert_eq!(stems(vec![not(Cond::range("aperture", Some(1.4), Some(2.8)))]), "CV");
        assert_eq!(not(Cond::one_of("lens", vec!["XF56mmF1.2 R".into()])).describe(), "nicht Objektiv: XF56mmF1.2 R");
        assert_eq!(serde_json::to_string(&not(Cond::is("flash", true))).unwrap(), r#"{"field":"flash","is":true,"not":true}"#);
        // registriertes Feld pro Aufnahme
        assert_eq!(stems(vec![Cond::range("test_score", Some(0.5), None)]), "A");
        // unbekannte Felder und leere Bedingungen filtern nicht
        assert_eq!(stems(vec![Cond::range("gibts_nicht", Some(1.0), None), Cond::one_of("lens", vec![" ".into()])]), "ABCV");

        // Beschreibung
        assert_eq!(Cond::range("aperture", Some(1.4), Some(2.8)).describe(), "Blende f/1,4 – f/2,8");
        assert_eq!(Cond::range("shutter", None, Some(1.0 / 250.0)).describe(), "Belichtungszeit bis 1/250 s");
        assert_eq!(Cond::range("test_score", Some(0.5), None).describe(), "Testwert ab 50 %");
        assert_eq!(Cond::is("flash", true).describe(), "Blitz: ausgelöst");

        // Vorhandene Werte und Grenzen
        let lens = field("lens").unwrap();
        assert_eq!(lens.choices(&lib.conn, 10).unwrap()[0], ("XF33mmF1.4 R LM WR".to_string(), 2));
        assert_eq!(ap.bounds(&lib.conn).unwrap(), Some((1.4, 8.0)));

        // JSON flach und rund
        let c = Cond::range("aperture", Some(1.4), None);
        assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"field":"aperture","min":1.4}"#);
        let q = crate::album::Query { conds: vec![c.clone(), Cond::is("flash", false)], ..Default::default() };
        let back: crate::album::Query = serde_json::from_str(&serde_json::to_string(&q).unwrap()).unwrap();
        assert_eq!(back, q);
        assert!(q.describe().contains("Blende ab f/1,4"));
    }

    #[test]
    fn parse_and_format() {
        let f = |k: &str| field(k).unwrap();
        assert_eq!(f("shutter").parse("1/250"), Some(0.004));
        assert_eq!(f("shutter").parse("2 s"), Some(2.0));
        assert_eq!(f("aperture").parse("f/2.8"), Some(2.8));
        assert_eq!(f("aperture").parse("2,8"), Some(2.8));
        assert_eq!(f("exposure_comp").parse("−0,7 EV"), Some(-0.7));
        assert_eq!(f("exposure_comp").parse("+1"), Some(1.0));
        assert_eq!(f("focal").parse("35 mm"), Some(35.0));
        assert_eq!(f("shutter").format(1.0 / 250.0), "1/250 s");
        assert_eq!(f("exposure_comp").format(-2.0 / 3.0), "−0,7 EV");
        assert_eq!(f("iso").format(3200.0), "3200");
        assert_eq!(f("focal35").format(50.0), "50 mm");
        assert_eq!(f("aperture").parse("x"), None);
    }
}
