//! Platzhalter-Vorlagen für Zielordner und Dateinamen.
//!
//! Syntax:
//! * `{date:yyyymmdd}` – Aufnahmedatum; Tokens `yyyy yy mm dd hh nn ss`
//! * `{name}` – Originalname ohne Endung, nach Anwendung der Entfernen-Muster
//! * `{orig}` – Originalname ohne Endung, unverändert
//! * `{num}` – Bildnummer (Ziffern am Ende des Originalnamens)
//! * `{ext}` – Originalendung ohne Punkt
//! * `{folder}` – bisheriger Ordner der Datei, `{fdate:…}` – Änderungsdatum der Datei
//! * `{camera}`, `{make}`, `{model}`, `{serial}`, `{lens}` – Kamera aus EXIF
//! * `{focal}`, `{focal35}`, `{aperture}`, `{shutter}`, `{iso}`, `{ev}`, `{program}` – Aufnahmedaten aus EXIF
//! * `{event}` – Ereignisname
//! * `{card}` – Name der SD-Karte
//! * `[ ... ]` – optionaler Abschnitt; entfällt, wenn ein Platzhalter darin leer ist
//!
//! [`PLACEHOLDERS`] ist die eine Liste aller Platzhalter mit Beschreibung – für die Hilfe-Zeilen
//! ([`placeholder_help`]) und den Platzhalter-Assistenten (`ui_kit::placeholder_field`).

use chrono::NaiveDateTime;
use regex::Regex;

use crate::meta::Meta;
use crate::{tk, tr};

/// Art des Arguments hinter dem Doppelpunkt (`{date:yyyymmdd}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    /// Kein Argument.
    None,
    /// Datumsformat aus [`DATE_TOKENS`].
    Date,
}

/// Ein Platzhalter mit Beschreibung (Bezeichnung und Text sind Übersetzungsschlüssel).
#[derive(Debug, Clone, Copy)]
pub struct Placeholder {
    /// Name in der Vorlage, z. B. `date` für `{date:…}`.
    pub key: &'static str,
    /// Kurzer Name (Übersetzungsschlüssel).
    pub label: &'static str,
    /// Was der Platzhalter einsetzt (Übersetzungsschlüssel).
    pub desc: &'static str,
    pub arg: Arg,
    /// Kann leer sein (z. B. ohne Ereignis) – dann bietet der Assistent `[ ]` an.
    pub may_be_empty: bool,
    /// Gruppe in der Platzhalter-Tabelle.
    pub group: Group,
}

/// Gruppen der Platzhalter-Tabelle (Reihenfolge wie in [`PLACEHOLDERS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Date,
    File,
    Camera,
    Sync,
}

impl Group {
    /// Überschrift (übersetzt).
    pub fn label(self) -> &'static str {
        match self {
            Group::Date => tr!("Datum"),
            Group::File => tr!("Datei"),
            Group::Camera => tr!("Kamera und Aufnahmedaten (EXIF)"),
            Group::Sync => tr!("Sync"),
        }
    }
}

impl Placeholder {
    /// Platzhalter als Text, `arg` nur bei [`Arg::Date`].
    pub fn text(&self, arg: &str) -> String {
        match self.arg {
            Arg::Date => format!("{{{}:{arg}}}", self.key),
            Arg::None => format!("{{{}}}", self.key),
        }
    }
}

/// Alle Platzhalter (Reihenfolge wie in der Auswahlliste und der Tabelle).
pub const PLACEHOLDERS: &[Placeholder] = &[
    ph("date", tk!("Aufnahmedatum"), tk!("Datum und Uhrzeit der Aufnahme im gewählten Format, z. B. Jahr, Monat, Tag."), Arg::Date, false, Group::Date),
    ph("fdate", tk!("Dateidatum"), tk!("Änderungsdatum der Datei im gewählten Format. Hilft bei Dateien ohne Aufnahmedatum."), Arg::Date, false, Group::Date),
    ph("name", tk!("Originalname (bereinigt)"), tk!("Originaler Dateiname ohne Endung, ohne die Teile aus „Aus Originalnamen entfernen“."), Arg::None, false, Group::File),
    ph("orig", tk!("Originalname"), tk!("Originaler Dateiname ohne Endung, unverändert."), Arg::None, false, Group::File),
    ph("num", tk!("Bildnummer"), tk!("Die Ziffern am Ende des Originalnamens, z. B. 0064 aus DSCF0064. Kann leer sein."), Arg::None, true, Group::File),
    ph("ext", tk!("Endung"), tk!("Originale Dateiendung ohne Punkt, z. B. RAF oder JPG."), Arg::None, false, Group::File),
    ph("folder", tk!("Bisheriger Ordner"), tk!("Name des Ordners, in dem die Datei bisher liegt, z. B. 100_FUJI auf der Karte."), Arg::None, true, Group::File),
    ph("camera", tk!("Kamera"), tk!("Hersteller und Modell zusammen, ohne doppelten Herstellernamen, z. B. FUJIFILM X-T5."), Arg::None, true, Group::Camera),
    ph("make", tk!("Kamerahersteller"), tk!("Hersteller aus den EXIF-Daten, z. B. FUJIFILM."), Arg::None, true, Group::Camera),
    ph("model", tk!("Kameramodell"), tk!("Kameramodell aus den EXIF-Daten, z. B. X-T5."), Arg::None, true, Group::Camera),
    ph("serial", tk!("Seriennummer"), tk!("Seriennummer der Kamera aus den EXIF-Daten."), Arg::None, true, Group::Camera),
    ph("lens", tk!("Objektiv"), tk!("Objektiv aus den EXIF-Daten."), Arg::None, true, Group::Camera),
    ph("focal", tk!("Brennweite"), tk!("Brennweite in Millimetern, z. B. 33mm."), Arg::None, true, Group::Camera),
    ph("focal35", tk!("Brennweite (Kleinbild)"), tk!("Brennweite umgerechnet auf Kleinbild, z. B. 50mm."), Arg::None, true, Group::Camera),
    ph("aperture", tk!("Blende"), tk!("Blendenwert, z. B. f2.8."), Arg::None, true, Group::Camera),
    ph("shutter", tk!("Belichtungszeit"), tk!("Belichtungszeit, z. B. 1-250s für 1/250 s (ein „/“ ist in Dateinamen nicht erlaubt)."), Arg::None, true, Group::Camera),
    ph("iso", tk!("ISO"), tk!("ISO-Wert der Aufnahme."), Arg::None, true, Group::Camera),
    ph("ev", tk!("Belichtungskorrektur"), tk!("Belichtungskorrektur in Lichtwerten, z. B. +0.7EV."), Arg::None, true, Group::Camera),
    ph("program", tk!("Belichtungsprogramm"), tk!("Belichtungsprogramm, z. B. Manuell oder Zeitautomatik (A)."), Arg::None, true, Group::Camera),
    ph("event", tk!("Ereignis"), tk!("Beim Sync eingegebener Ereignisname. Kann leer sein."), Arg::None, true, Group::Sync),
    ph("card", tk!("Kartenname"), tk!("Name der SD-Karte, wie unter SD-Karten gespeichert."), Arg::None, true, Group::Sync),
];

const fn ph(key: &'static str, label: &'static str, desc: &'static str, arg: Arg, may_be_empty: bool, group: Group) -> Placeholder {
    Placeholder { key, label, desc, arg, may_be_empty, group }
}

/// Vorgabe für „Aus Originalnamen entfernen“: Muster mit Erklärung (Übersetzungsschlüssel).
///
/// Zusammen machen sie Kameranamen wieder eindeutig, auch wenn eine Datei schon einmal mit
/// Datum/Uhrzeit umbenannt wurde oder eine Kopie „(1)“ heißt – so entsteht kein doppeltes Datum.
pub const DEFAULT_REMOVE_PATTERNS: &[(&str, &str)] = &[
    (r"\s", tk!("Leerzeichen entfernen: „DSCF 0064“ wird zu „DSCF0064“.")),
    (r"\d{8}_", tk!("Ein vorangestelltes Datum mit Unterstrich entfernen, z. B. „20261206_“. So wird ein schon umbenanntes Foto nicht doppelt datiert.")),
    (r"\d{6}_", tk!("Eine vorangestellte Uhrzeit mit Unterstrich entfernen, z. B. „215934_“.")),
    (r"\(\d\)", tk!("Kopien-Zusatz entfernen, z. B. „(1)“ aus „DSCF0064 (1)“.")),
];

/// Die Vorgabe-Muster als Liste (für Konfigurationen).
pub fn default_remove_patterns() -> Vec<String> {
    DEFAULT_REMOVE_PATTERNS.iter().map(|(p, _)| p.to_string()).collect()
}

/// Erklärung zu einem Vorgabe-Muster (übersetzt), `None` bei eigenen Mustern.
pub fn pattern_explanation(pattern: &str) -> Option<&'static str> {
    DEFAULT_REMOVE_PATTERNS.iter().find(|(p, _)| *p == pattern.trim()).map(|(_, d)| crate::i18n::t(d))
}

/// Bausteine des Datumsformats (Groß-/Kleinschreibung egal) mit Beschreibung.
pub const DATE_TOKENS: &[(&str, &str)] = &[
    ("yyyy", tk!("Jahr, vierstellig")),
    ("yy", tk!("Jahr, zweistellig")),
    ("mm", tk!("Monat")),
    ("dd", tk!("Tag")),
    ("hh", tk!("Stunde")),
    ("nn", tk!("Minute")),
    ("ss", tk!("Sekunde")),
];

/// Häufige Datumsformate zur Auswahl im Assistenten.
pub const DATE_PRESETS: &[&str] = &["yyyymmdd", "yyyy-mm-dd", "yyyy", "mm", "dd", "yyyy-mm", "hhnnss", "yyyymmdd_hhnnss"];

/// Platzhalter zum Namen (`date`, `event` …).
pub fn placeholder(key: &str) -> Option<&'static Placeholder> {
    PLACEHOLDERS.iter().find(|p| p.key.eq_ignore_ascii_case(key))
}

/// Platzhalter mit Standard-Argument, wie er in der Tabelle und im Beispiel steht.
pub fn sample_text(p: &Placeholder) -> String {
    match p.arg {
        Arg::Date => p.text("yyyymmdd"),
        Arg::None => p.text(""),
    }
}

/// Hinweise unter der Platzhalter-Tabelle: Datumsformat, optionale Teile, Tipp (übersetzt).
pub fn placeholder_notes() -> String {
    let mut out = String::new();
    let tokens: Vec<String> = DATE_TOKENS.iter().map(|(t, d)| format!("{t} = {}", crate::i18n::t(d))).collect();
    out.push_str(&tr!("Datumsformat: {tokens}", tokens = tokens.join(", ")));
    out.push('\n');
    out.push_str(&tr!("[ … ] optionaler Teil: entfällt, wenn ein Platzhalter darin leer ist, z. B. [_{e}]", e = "{event}"));
    out.push('\n');
    out.push_str(&tr!("Tipp: „{b}“ tippen öffnet die Auswahl aller Platzhalter.", b = '{'));
    out
}

/// Beispielwerte für Vorschauen (Aufnahme vom 06.12.2026, 21:59:34).
pub fn sample_meta() -> Meta {
    Meta {
        taken: chrono::NaiveDate::from_ymd_opt(2026, 12, 6).and_then(|d| d.and_hms_opt(21, 59, 34)),
        make: "FUJIFILM".into(),
        model: "X-T5".into(),
        lens: "XF16-55mmF2.8 R LM WR".into(),
        iso: "200".into(),
        serial: "1234567".into(),
        shot: Some(crate::exif_values::Values {
            aperture: Some(2.8),
            shutter_s: Some(1.0 / 250.0),
            iso: Some(200),
            focal_mm: Some(33.0),
            focal35_mm: Some(50.0),
            exposure_comp: Some(0.67),
            flash: Some(false),
            camera: "FUJIFILM X-T5".into(),
            lens: "XF16-55mmF2.8 R LM WR".into(),
            program: tk!("Zeitautomatik (A)").into(),
            look: None,
        }),
        modified: chrono::NaiveDate::from_ymd_opt(2026, 12, 7).and_then(|d| d.and_hms_opt(8, 15, 0)),
        folder: "100_FUJI".into(),
        ..Default::default()
    }
}

/// Wert eines Platzhalters mit den Beispielwerten (für die Vorschau im Assistenten).
pub fn example(text: &str) -> Result<String, String> {
    let meta = sample_meta();
    let v = Values { taken: meta.taken, name: "DSCF0064", orig: "DSCF0064", ext: "RAF", meta: &meta, event: tr!("Weihnachtsmarkt"), card: "X-T5" };
    render(text, &v)
}

pub struct Values<'a> {
    pub taken: Option<NaiveDateTime>,
    pub name: &'a str,
    pub orig: &'a str,
    pub ext: &'a str,
    pub meta: &'a Meta,
    pub event: &'a str,
    pub card: &'a str,
}

pub fn compile_patterns(patterns: &[String]) -> Result<Vec<Regex>, String> {
    patterns
        .iter()
        .filter(|p| !p.trim().is_empty())
        .map(|p| Regex::new(p).map_err(|e| tr!("Muster „{p}“: {e}", p, e)))
        .collect()
}

pub fn clean_name(stem: &str, patterns: &[Regex]) -> String {
    let mut s = stem.to_string();
    for re in patterns {
        s = re.replace_all(&s, "").into_owned();
    }
    if s.is_empty() { stem.to_string() } else { s }
}

/// Datum nach einem Format aus [`DATE_TOKENS`]; andere Zeichen bleiben stehen.
pub fn format_date(dt: &NaiveDateTime, fmt: &str) -> String {
    let mut out = String::new();
    let mut rest = fmt;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let (val, len) = if lower.starts_with("yyyy") {
            (dt.format("%Y").to_string(), 4)
        } else if lower.starts_with("yy") {
            (dt.format("%y").to_string(), 2)
        } else if lower.starts_with("mm") {
            (dt.format("%m").to_string(), 2)
        } else if lower.starts_with("dd") {
            (dt.format("%d").to_string(), 2)
        } else if lower.starts_with("hh") {
            (dt.format("%H").to_string(), 2)
        } else if lower.starts_with("nn") {
            (dt.format("%M").to_string(), 2)
        } else if lower.starts_with("ss") {
            (dt.format("%S").to_string(), 2)
        } else {
            let c = rest.chars().next().unwrap();
            (c.to_string(), c.len_utf8())
        };
        out.push_str(&val);
        rest = &rest[len..];
    }
    out
}

/// Ersetzt Zeichen, die in Windows-Dateinamen nicht erlaubt sind.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn value_of(key: &str, arg: Option<&str>, v: &Values) -> Result<String, String> {
    let s = match key {
        "date" => match v.taken {
            Some(dt) => format_date(&dt, arg.unwrap_or("yyyymmdd")),
            None => String::new(),
        },
        "fdate" => v.meta.modified.map(|dt| format_date(&dt, arg.unwrap_or("yyyymmdd"))).unwrap_or_default(),
        "name" => v.name.to_string(),
        "num" => image_number(v.orig).to_string(),
        "folder" => v.meta.folder.clone(),
        "camera" => match v.meta.shot.as_ref().map(|s| s.camera.clone()).filter(|c| !c.is_empty()) {
            Some(c) => c,
            None => crate::meta::camera_name(&v.meta.make, &v.meta.model),
        },
        "focal" => shot(v, |s| s.focal_mm.map(|f| format!("{}mm", num(f, 1)))),
        "focal35" => shot(v, |s| s.focal35_mm.map(|f| format!("{}mm", num(f, 0)))),
        "aperture" => shot(v, |s| s.aperture.map(|a| format!("f{}", num(a, 1)))),
        "shutter" => shot(v, |s| s.shutter_s.map(shutter_text)),
        "ev" => shot(v, |s| s.exposure_comp.map(|e| if e == 0.0 { "0EV".to_string() } else { format!("{:+}EV", (e * 10.0).round() / 10.0) })),
        "program" => shot(v, |s| Some(crate::i18n::t(&s.program).to_string()).filter(|p| !p.is_empty())),
        "orig" => v.orig.to_string(),
        "ext" => v.ext.to_string(),
        "make" => v.meta.make.clone(),
        "model" => v.meta.model.clone(),
        "lens" => v.meta.lens.clone(),
        "iso" => match v.meta.iso.trim() {
            "" => shot(v, |s| s.iso.map(|i| i.to_string())),
            i => i.to_string(),
        },
        "serial" => v.meta.serial.clone(),
        "event" => v.event.to_string(),
        "card" => v.card.to_string(),
        other => return Err(tr!("Unbekannter Platzhalter {name}", name = format!("{{{other}}}"))),
    };
    Ok(sanitize(&s))
}

/// Aufnahmewert aus den EXIF-Zahlen (leer, wenn nicht vorhanden).
fn shot(v: &Values, f: impl Fn(&crate::exif_values::Values) -> Option<String>) -> String {
    v.meta.shot.as_ref().and_then(f).unwrap_or_default()
}

/// Zahl mit höchstens `digits` Nachkommastellen, ohne Nullen am Ende (Punkt als Trenner).
fn num(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// Belichtungszeit für Dateinamen: „1-250s“ statt „1/250 s“, ab einer Sekunde „2s“ bzw. „0.5s“.
fn shutter_text(s: f64) -> String {
    if s < 0.4 {
        format!("1-{}s", (1.0 / s).round())
    } else {
        format!("{}s", num(s, 1))
    }
}

/// Ziffern am Ende eines Namens (`DSCF0064` → `0064`), leer ohne Ziffern.
pub fn image_number(stem: &str) -> &str {
    let start = stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    &stem[start..]
}

/// Rendert eine Vorlage. Fehler bei unbekannten Platzhaltern oder fehlenden Klammern.
pub fn render(template: &str, v: &Values) -> Result<String, String> {
    let mut out = String::new();
    let mut group: Option<(String, bool)> = None; // (Inhalt, alle Platzhalter gefüllt)
    let mut chars = template.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' => {
                // Klammern als Platzhalter, damit sie nicht als `{…}` gelesen werden
                let end = template[i..].find('}').ok_or_else(|| tr!("„{a}“ ohne „{b}“", a = '{', b = '}'))? + i;
                let inner = &template[i + 1..end];
                let (key, arg) = match inner.split_once(':') {
                    Some((k, a)) => (k.trim(), Some(a)),
                    None => (inner.trim(), None),
                };
                let val = value_of(&key.to_ascii_lowercase(), arg, v)?;
                match &mut group {
                    Some((buf, ok)) => {
                        if val.is_empty() {
                            *ok = false;
                        }
                        buf.push_str(&val);
                    }
                    None => out.push_str(&val),
                }
                while let Some((j, _)) = chars.peek() {
                    if *j <= end { chars.next(); } else { break; }
                }
            }
            '}' => return Err(tr!("„{a}“ ohne „{b}“", a = '}', b = '{')),
            '[' => {
                if group.is_some() {
                    return Err(tr!("Verschachtelte [ ] sind nicht erlaubt").into());
                }
                group = Some((String::new(), true));
            }
            ']' => {
                let (buf, ok) = group.take().ok_or_else(|| tr!("„{a}“ ohne „{b}“", a = ']', b = '['))?;
                if ok {
                    out.push_str(&buf);
                }
            }
            _ => match &mut group {
                Some((buf, _)) => buf.push(c),
                None => out.push(c),
            },
        }
    }
    if group.is_some() {
        return Err(tr!("„{a}“ ohne „{b}“", a = '[', b = ']'));
    }
    Ok(out)
}

/// Entfernt in jedem Pfadteil führende/abschließende Leerzeichen und Punkte am Ende.
/// macOS/Linux: `\` aus Windows-Vorlagen gilt dort als Trenner `/`.
pub fn tidy_path(p: &str) -> String {
    #[cfg(not(windows))]
    let p = &p.replace('\\', "/");
    let sep = crate::os::SEP_STR;
    let parts: Vec<String> = p
        .split(sep)
        .enumerate()
        .map(|(i, part)| {
            if i == 0 && part.ends_with(':') {
                part.to_string()
            } else {
                part.trim().trim_end_matches('.').to_string()
            }
        })
        .collect();
    let mut s = parts.join(sep);
    // doppelte Trenner zusammenfassen; Windows-Freigaben (`\\nas\…`) bleiben unberührt
    let double = format!("{sep}{sep}");
    if !(cfg!(windows) && s.starts_with(&double)) {
        while s.contains(&double) {
            s = s.replace(&double, sep);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn vals<'a>(meta: &'a Meta, event: &'a str) -> Values<'a> {
        Values {
            taken: Some(NaiveDate::from_ymd_opt(2026, 12, 6).unwrap().and_hms_opt(21, 59, 34).unwrap()),
            name: "DSCF0064",
            orig: "DSCF0064",
            ext: "RAF",
            meta,
            event,
            card: "X-T5",
        }
    }

    #[test]
    fn renders_user_scheme() {
        let m = Meta::default();
        let v = vals(&m, "");
        assert_eq!(
            render(r"D:\Fotos\Fuji XT5\Catalog\{date:yyyy}\{date:mm}\{date:yyyymmdd}[_{event}]", &v).unwrap(),
            r"D:\Fotos\Fuji XT5\Catalog\2026\12\20261206"
        );
        assert_eq!(render("{date:yyyymmdd}_{date:hhnnss}_{name}", &v).unwrap(), "20261206_215934_DSCF0064");
        let v = vals(&m, "Weihnachtsmarkt");
        assert_eq!(render(r"{date:yyyymmdd}[_{event}]", &v).unwrap(), "20261206_Weihnachtsmarkt");
    }

    #[test]
    fn every_placeholder_renders() {
        let m = Meta::default();
        let v = vals(&m, "Fest");
        for p in PLACEHOLDERS {
            let t = p.text("yyyymmdd");
            assert!(render(&t, &v).is_ok(), "{t}");
            assert!(example(&t).is_ok(), "{t}");
        }
        for f in DATE_PRESETS {
            assert!(!example(&format!("{{date:{f}}}")).unwrap().contains('y'), "{f}");
        }
        assert_eq!(example("{date:yyyy-mm-dd}").unwrap(), "2026-12-06");
        assert!(placeholder("EVENT").is_some_and(|p| p.may_be_empty));
    }

    #[test]
    fn errors() {
        let m = Meta::default();
        let v = vals(&m, "");
        assert!(render("{foo}", &v).is_err());
        assert!(render("[{event}", &v).is_err());
        assert!(render("{date", &v).is_err());
    }

    #[test]
    fn exif_and_file_placeholders() {
        assert_eq!(example("{camera}").unwrap(), "FUJIFILM X-T5");
        assert_eq!(example("{focal}_{focal35}_{aperture}_{shutter}_{iso}_{ev}").unwrap(), "33mm_50mm_f2.8_1-250s_200_+0.7EV");
        assert_eq!(example("{num}_{folder}_{fdate:yyyy-mm-dd}").unwrap(), "0064_100_FUJI_2026-12-07");
        assert_eq!(image_number("IMG"), "");
        assert_eq!(shutter_text(2.0), "2s");
        assert_eq!(shutter_text(0.5), "0.5s");
        // Ohne EXIF-Zahlen bleiben die Werte leer, optionale Teile entfallen
        let m = Meta::default();
        let v = vals(&m, "");
        assert_eq!(render("a[_{aperture}][_{program}]", &v).unwrap(), "a");
    }

    #[test]
    fn default_patterns_are_explained() {
        assert_eq!(default_remove_patterns(), crate::sync_config::Config::default().remove_patterns);
        for p in default_remove_patterns() {
            assert!(pattern_explanation(&p).is_some(), "{p}");
        }
        assert!(pattern_explanation("x").is_none());
    }

    #[test]
    fn cleans_names() {
        let pats = compile_patterns(&default_remove_patterns()).unwrap();
        assert_eq!(clean_name("20261206_215934_DSCF0064", &pats), "DSCF0064");
        assert_eq!(clean_name("DSCF 0064 (1)", &pats), "DSCF0064");
        assert_eq!(clean_name("DSCF0064", &pats), "DSCF0064");
    }
}
