//! Platzhalter-Vorlagen für Zielordner und Dateinamen.
//!
//! Syntax:
//! * `{date:yyyymmdd}` – Aufnahmedatum; Tokens `yyyy yy mm dd hh nn ss`
//! * `{name}` – Originalname ohne Endung, nach Anwendung der Entfernen-Muster
//! * `{orig}` – Originalname ohne Endung, unverändert
//! * `{ext}` – Originalendung ohne Punkt
//! * `{make}`, `{model}`, `{lens}`, `{iso}`, `{serial}` – EXIF-Werte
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

/// Alle Platzhalter (Reihenfolge wie in der Auswahlliste).
pub const PLACEHOLDERS: &[Placeholder] = &[
    Placeholder { key: "date", label: tk!("Aufnahmedatum"), desc: tk!("Datum und Uhrzeit der Aufnahme im gewählten Format, z. B. Jahr, Monat, Tag."), arg: Arg::Date, may_be_empty: false },
    Placeholder { key: "name", label: tk!("Originalname (bereinigt)"), desc: tk!("Originaler Dateiname ohne Endung, ohne die Teile aus „Aus Originalnamen entfernen“."), arg: Arg::None, may_be_empty: false },
    Placeholder { key: "orig", label: tk!("Originalname"), desc: tk!("Originaler Dateiname ohne Endung, unverändert."), arg: Arg::None, may_be_empty: false },
    Placeholder { key: "ext", label: tk!("Endung"), desc: tk!("Originale Dateiendung ohne Punkt, z. B. RAF oder JPG."), arg: Arg::None, may_be_empty: false },
    Placeholder { key: "event", label: tk!("Ereignis"), desc: tk!("Beim Sync eingegebener Ereignisname. Kann leer sein."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "card", label: tk!("Kartenname"), desc: tk!("Name der SD-Karte, wie unter SD-Karten gespeichert."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "make", label: tk!("Kamerahersteller"), desc: tk!("Hersteller aus den EXIF-Daten, z. B. FUJIFILM."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "model", label: tk!("Kameramodell"), desc: tk!("Kameramodell aus den EXIF-Daten, z. B. X-T5."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "lens", label: tk!("Objektiv"), desc: tk!("Objektiv aus den EXIF-Daten."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "iso", label: tk!("ISO"), desc: tk!("ISO-Wert der Aufnahme."), arg: Arg::None, may_be_empty: true },
    Placeholder { key: "serial", label: tk!("Seriennummer"), desc: tk!("Seriennummer der Kamera aus den EXIF-Daten."), arg: Arg::None, may_be_empty: true },
];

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

/// Kurzübersicht aller Platzhalter für die Oberfläche (übersetzt, aus [`PLACEHOLDERS`]).
pub fn placeholder_help() -> String {
    let mut out = String::new();
    for p in PLACEHOLDERS {
        let text = match p.arg {
            Arg::Date => p.text("yyyymmdd"),
            Arg::None => p.text(""),
        };
        out.push_str(&format!("{text}  {}\n", crate::i18n::t(p.label)));
    }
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
        "name" => v.name.to_string(),
        "orig" => v.orig.to_string(),
        "ext" => v.ext.to_string(),
        "make" => v.meta.make.clone(),
        "model" => v.meta.model.clone(),
        "lens" => v.meta.lens.clone(),
        "iso" => v.meta.iso.clone(),
        "serial" => v.meta.serial.clone(),
        "event" => v.event.to_string(),
        "card" => v.card.to_string(),
        other => return Err(tr!("Unbekannter Platzhalter {name}", name = format!("{{{other}}}"))),
    };
    Ok(sanitize(&s))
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
    fn cleans_names() {
        let pats = compile_patterns(&[r"\s".into(), r"\d{8}_".into(), r"\d{6}_".into(), r"\(\d\)".into()]).unwrap();
        assert_eq!(clean_name("20261206_215934_DSCF0064", &pats), "DSCF0064");
        assert_eq!(clean_name("DSCF 0064 (1)", &pats), "DSCF0064");
        assert_eq!(clean_name("DSCF0064", &pats), "DSCF0064");
    }
}
