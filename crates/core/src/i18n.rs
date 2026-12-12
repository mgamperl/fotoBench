//! Sprache der Oberfläche (Deutsch/Englisch) für fotoSync, fotoLib und fotoViewer.
//!
//! **Verfahren:** Der deutsche Text im Quelltext ist zugleich der Schlüssel:
//! `tr!("Abbrechen")`, mit Platzhaltern `tr!("{n} Fotos gelöscht", n = count)` (nur `{name}`,
//! Zahlen vorher formatieren), Mehrzahl über `trn!(count, "{n} Foto", "{n} Fotos")`. Texte in
//! Konstanten-Tabellen markiert `tk!("Blende")` (liefert den Text unverändert) und übersetzt erst
//! die Anzeige mit [`t`]. Die englischen Fassungen stehen in `crates/core/i18n/*.tsv`
//! (`deutsch<TAB>englisch`, `\n`/`\t`/`\\` maskiert, `#` am Zeilenanfang = Kommentar), je Bereich
//! eine Datei; `build.rs` bettet alle ein, beim ersten Zugriff landen sie in einer HashMap.
//!
//! **Warum so:** keine schwere Abhängigkeit (gettext, fluent), der Text bleibt lesbar dort, wo er
//! benutzt wird, Deutsch kostet nichts (kein Nachschlagen), und eine fehlende Übersetzung zeigt
//! den deutschen Text (einmalige Debug-Meldung) statt eines Schlüssels. Der Test
//! `all_keys_translated` liest alle `tr!`/`trn!`/`tk!` aus den Quellen aller Crates und schlägt
//! fehl, wenn ein englischer Eintrag fehlt oder die Platzhalter nicht passen.
//!
//! **Bewusst deutsch** bleiben Log-Meldungen, Kommentare, MCP-Beschreibungen, XMP-Inhalte,
//! Stichwörter und gespeicherte Werte (z. B. Filterwerte dynamischer Alben) – übersetzt wird
//! nur die Anzeige.
//!
//! **Einstellung:** gemeinsam für alle Programme in `%APPDATA%\fotoSync\ui.toml`
//! (`language = "auto" | "de" | "en"`); „auto“ nimmt die Systemsprache (Deutsch, wenn deutsch,
//! sonst Englisch). `FOTO_LANG=de|en` erzwingt eine Sprache (Screenshot-Hooks, Tests).
//! [`poll`] prüft die Datei höchstens alle zwei Sekunden, so übernehmen laufende Programme eine
//! Umstellung ohne Neustart.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};

include!(concat!(env!("OUT_DIR"), "/i18n_tables.rs"));

/// Angezeigte Sprache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

/// Einstellung des Nutzers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    /// Systemsprache
    #[default]
    Auto,
    De,
    En,
}

impl Choice {
    pub const ALL: [Choice; 3] = [Choice::Auto, Choice::De, Choice::En];

    fn key(self) -> &'static str {
        match self {
            Choice::Auto => "auto",
            Choice::De => "de",
            Choice::En => "en",
        }
    }

    fn parse(s: &str) -> Choice {
        match s.trim().to_ascii_lowercase().as_str() {
            "de" | "deutsch" | "german" => Choice::De,
            "en" | "english" | "englisch" => Choice::En,
            _ => Choice::Auto,
        }
    }

    /// Bezeichnung in der Auswahl (Sprachnamen in ihrer eigenen Sprache).
    pub fn label(self) -> &'static str {
        match self {
            Choice::Auto => t("Automatisch (Systemsprache)"),
            Choice::De => "Deutsch",
            Choice::En => "English",
        }
    }
}

/// 0 = Deutsch, 1 = Englisch. Ohne [`init`] (Unit-Tests) bleibt es bei Deutsch.
static LANG: AtomicU8 = AtomicU8::new(0);
/// Zählt Umschaltungen – Programme vergleichen ihn, um Fenstertitel oder Tray-Menü neu zu setzen.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Aktuelle Sprache.
pub fn lang() -> Lang {
    if LANG.load(Ordering::Relaxed) == 1 { Lang::En } else { Lang::De }
}

/// Zähler der Umschaltungen (siehe [`GENERATION`]).
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// Sprache nur für diesen Prozess setzen.
pub fn set_lang(l: Lang) {
    let v = if l == Lang::En { 1 } else { 0 };
    if LANG.swap(v, Ordering::Relaxed) != v {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// `%APPDATA%\fotoSync\ui.toml`
pub fn config_file() -> PathBuf {
    crate::paths::app_dir().join("ui.toml")
}

/// Per `FOTO_LANG` erzwungene Sprache (Screenshot-Hooks, Tests).
pub fn forced() -> Option<Lang> {
    match std::env::var("FOTO_LANG").ok()?.trim().to_ascii_lowercase().as_str() {
        "de" => Some(Lang::De),
        "en" => Some(Lang::En),
        _ => None,
    }
}

/// Gespeicherte Einstellung (fehlt die Datei: automatisch).
pub fn choice() -> Choice {
    let text = std::fs::read_to_string(config_file()).unwrap_or_default();
    parse_choice(&text)
}

fn parse_choice(text: &str) -> Choice {
    text.parse::<toml::Table>()
        .ok()
        .and_then(|t| t.get("language").and_then(|v| v.as_str()).map(Choice::parse))
        .unwrap_or_default()
}

/// Sprache, die eine Einstellung ergibt.
pub fn resolve(c: Choice) -> Lang {
    match c {
        Choice::De => Lang::De,
        Choice::En => Lang::En,
        Choice::Auto => system_lang(),
    }
}

/// Beim Programmstart: Sprache aus `FOTO_LANG`, `ui.toml` bzw. dem System übernehmen.
pub fn init() {
    let l = forced().unwrap_or_else(|| resolve(choice()));
    set_lang(l);
    *POLL.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), mtime()));
    log::info!("Sprache der Oberfläche: {l:?}");
}

/// Einstellung speichern (für alle Programme) und hier sofort anwenden.
pub fn set_choice(c: Choice) -> Result<()> {
    let path = config_file();
    let mut table = std::fs::read_to_string(&path).ok().and_then(|t| t.parse::<toml::Table>().ok()).unwrap_or_default();
    table.insert("language".into(), toml::Value::String(c.key().into()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
    }
    let text = toml::to_string(&table).context("ui.toml erzeugen")?;
    std::fs::write(&path, text).with_context(|| format!("{} schreiben", path.display()))?;
    if forced().is_none() {
        set_lang(resolve(c));
    }
    *POLL.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), mtime()));
    log::info!("Sprache der Oberfläche umgestellt: {c:?}");
    Ok(())
}

static POLL: Mutex<Option<(Instant, Option<SystemTime>)>> = Mutex::new(None);

fn mtime() -> Option<SystemTime> {
    std::fs::metadata(config_file()).and_then(|m| m.modified()).ok()
}

/// Höchstens alle zwei Sekunden prüfen, ob ein anderes Programm die Sprache umgestellt hat.
/// Einmal je Bild aufrufen; `true`, wenn sich die Sprache geändert hat.
pub fn poll() -> bool {
    let mut g = POLL.lock().unwrap_or_else(|e| e.into_inner());
    let Some((last, seen)) = g.as_mut() else { return false };
    if last.elapsed() < Duration::from_secs(2) {
        return false;
    }
    *last = Instant::now();
    let m = mtime();
    if m == *seen {
        return false;
    }
    *seen = m;
    drop(g);
    if forced().is_some() {
        return false;
    }
    let before = lang();
    set_lang(resolve(choice()));
    lang() != before
}

/// Systemsprache: Deutsch, wenn die Oberfläche des Systems deutsch ist, sonst Englisch.
pub fn system_lang() -> Lang {
    #[cfg(windows)]
    {
        // Untere 10 Bit der LANGID = Hauptsprache, 0x07 = Deutsch
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        if id & 0x3ff == 0x07 { Lang::De } else { Lang::En }
    }
    #[cfg(not(windows))]
    {
        let v = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default();
        if v.to_ascii_lowercase().starts_with("de") { Lang::De } else { Lang::En }
    }
}

// ---------------------------------------------------------------------------
// Tabellen

/// Zeile einer Tabelle zurück in Text: `\n`, `\t`, `\\`.
fn unescape(s: &'static str) -> Cow<'static, str> {
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    Cow::Owned(out)
}

/// Einträge einer Tabelle (deutsch, englisch); Leerzeilen, Kommentare und Zeilen ohne
/// englischen Text werden übersprungen.
fn parse_table(text: &'static str) -> Vec<(Cow<'static, str>, Cow<'static, str>)> {
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            let (de, en) = l.split_once('\t')?;
            (!en.is_empty()).then(|| (unescape(de), unescape(en)))
        })
        .collect()
}

fn leak(c: Cow<'static, str>) -> &'static str {
    match c {
        Cow::Borrowed(s) => s,
        Cow::Owned(s) => Box::leak(s.into_boxed_str()),
    }
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    static T: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::new();
        for (_, text) in TABLES {
            for (de, en) in parse_table(text) {
                m.insert(leak(de), leak(en));
            }
        }
        m
    })
}

fn missing(de: &str) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if g.get_or_insert_with(HashSet::new).insert(de.to_string()) {
        log::debug!("Übersetzung fehlt: {de:?}");
    }
}

/// Text in der aktuellen Sprache (deutscher Text = Schlüssel). Fehlt die Übersetzung, bleibt
/// es beim deutschen Text. Für Texte, die im Quelltext stehen, `tr!` bzw. `tk!` nehmen, damit
/// der Test sie findet.
pub fn t(de: &str) -> &str {
    if lang() == Lang::De {
        return de;
    }
    match table().get(de) {
        Some(en) => en,
        None => {
            missing(de);
            de
        }
    }
}

/// Einzahl oder Mehrzahl (gleiche Regel im Deutschen und Englischen: genau 1 = Einzahl).
pub fn plural<'a>(n: i64, one: &'a str, many: &'a str) -> &'a str {
    t(if n == 1 { one } else { many })
}

/// Platzhalter `{name}` füllen (`{{`/`}}` = geschweifte Klammer); unbekannte bleiben stehen.
pub fn fill(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if let Some(end) = tail.strip_prefix('{').and_then(|t| t.find('}'))
            && let Some((_, v)) = args.iter().find(|(k, _)| *k == &tail[1..=end])
        {
            use std::fmt::Write as _;
            let _ = write!(out, "{v}");
            rest = &tail[end + 2..];
            continue;
        }
        out.push_str(&tail[..1]);
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// Übersetzt die Oberfläche: `tr!("Text")` → `&str`, `tr!("{n} Fotos", n = x)` → `String`.
/// Ein Name ohne `=` nimmt die gleichnamige Variable: `tr!("{name} fehlt", name)`.
#[macro_export]
macro_rules! tr {
    ($s:literal $(,)?) => {
        $crate::i18n::t($s)
    };
    ($s:literal, $($k:ident $(= $v:expr)?),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::t($s), &[$((stringify!($k), &($crate::__tr_arg!($k $(= $v)?)) as &dyn ::std::fmt::Display)),+])
    };
}

/// Einzahl/Mehrzahl: `trn!(count, "{n} Foto", "{n} Fotos")`; `{n}` ist die Anzahl, solange
/// kein eigenes `n = …` (z. B. mit Tausenderpunkt) mitgegeben wird.
#[macro_export]
macro_rules! trn {
    ($n:expr, $one:literal, $many:literal $(, $k:ident $(= $v:expr)?)* $(,)?) => {{
        let __n = $n;
        $crate::i18n::fill(
            $crate::i18n::plural(__n as i64, $one, $many),
            &[$((stringify!($k), &($crate::__tr_arg!($k $(= $v)?)) as &dyn ::std::fmt::Display),)* ("n", &__n as &dyn ::std::fmt::Display)],
        )
    }};
}

/// Markiert einen Text als Übersetzungsschlüssel, ohne ihn zu übersetzen (für Konstanten;
/// angezeigt wird er mit `i18n::t`).
#[macro_export]
macro_rules! tk {
    ($s:literal) => {
        $s
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __tr_arg {
    ($k:ident) => {
        $k
    };
    ($k:ident = $v:expr) => {
        $v
    };
}

// ---------------------------------------------------------------------------
// Zahlen und Daten

/// Dezimalzeichen der Sprache.
pub fn decimal_sep(l: Lang) -> char {
    if l == Lang::De { ',' } else { '.' }
}

/// Tausendertrenner der Sprache.
pub fn thousands_sep(l: Lang) -> char {
    if l == Lang::De { '.' } else { ',' }
}

/// Kommazahl mit `prec` Nachkommastellen: „2,8“ bzw. „2.8“.
pub fn decimal(x: f64, prec: usize) -> String {
    let s = format!("{x:.prec$}");
    if lang() == Lang::De { s.replace('.', ",") } else { s }
}

/// Monatsname (1–12).
pub fn month_name(m: u32) -> &'static str {
    const DE: [&str; 12] = ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"];
    const EN: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let i = (m.clamp(1, 12) - 1) as usize;
    if lang() == Lang::De { DE[i] } else { EN[i] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn fill_placeholders() {
        assert_eq!(fill("{n} Fotos in {dir}", &[("n", &3), ("dir", &"A")]), "3 Fotos in A");
        assert_eq!(fill("{{x}} {y}", &[("n", &1)]), "{x} {y}");
        assert_eq!(fill("ohne", &[]), "ohne");
        assert_eq!(fill("„{a}“ – {a}", &[("a", &"ä")]), "„ä“ – ä");
    }

    #[test]
    fn macros_expand() {
        // Ohne init: Deutsch
        let n = 2;
        assert_eq!(tr!("{n} Fotos", n), "2 Fotos");
        assert_eq!(tr!("{n} Fotos", n = n + 1), "3 Fotos");
        assert_eq!(trn!(1, "{n} Foto", "{n} Fotos"), "1 Foto");
        assert_eq!(trn!(5usize, "{n} Foto", "{n} Fotos", n = "fünf"), "fünf Fotos");
        assert_eq!(tk!("Blende"), "Blende");
    }

    #[test]
    fn table_lines() {
        let rows = parse_table("# Kommentar\nA\tB\nZwei\\nZeilen\tTwo\\nlines\nleer\t\n\nC\tD\r\n");
        let rows: Vec<(String, String)> = rows.into_iter().map(|(a, b)| (a.into_owned(), b.into_owned())).collect();
        assert_eq!(rows, vec![("A".into(), "B".into()), ("Zwei\nZeilen".into(), "Two\nlines".into()), ("C".into(), "D".into())]);
    }

    #[test]
    fn choice_file() {
        assert_eq!(parse_choice(""), Choice::Auto);
        assert_eq!(parse_choice("language = \"en\"\n"), Choice::En);
        assert_eq!(parse_choice("language = \"de\"\nanderes = 1\n"), Choice::De);
        assert_eq!(parse_choice("language = \"xx\""), Choice::Auto);
    }

    // -----------------------------------------------------------------------
    // Prüfung: alle Schlüssel im Quelltext übersetzt

    /// Rust-Zeichenkettenliteral ab `s[0] == '"'` lesen; liefert Inhalt und Rest.
    fn read_literal(s: &str) -> Option<(String, &str)> {
        let mut out = String::new();
        let mut it = s.char_indices().skip(1).peekable();
        while let Some((i, c)) = it.next() {
            match c {
                '"' => return Some((out, &s[i + 1..])),
                '\\' => {
                    let (_, e) = it.next()?;
                    match e {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        '0' => out.push('\0'),
                        '\\' | '"' | '\'' => out.push(e),
                        'u' => {
                            let mut hex = String::new();
                            for (_, h) in it.by_ref() {
                                match h {
                                    '{' => {}
                                    '}' => break,
                                    _ => hex.push(h),
                                }
                            }
                            out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                        }
                        '\n' | '\r' => {
                            // Zeilenfortsetzung: folgende Leerzeichen überspringen
                            while it.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                                it.next();
                            }
                        }
                        _ => return None,
                    }
                }
                _ => out.push(c),
            }
        }
        None
    }

    /// Alle Schlüssel aus einem Quelltext: (Schlüssel, Zeile).
    fn keys_in(src: &str) -> Vec<(String, usize)> {
        let mut keys = Vec::new();
        for mac in ["tr!(", "trn!(", "tk!("] {
            let mut from = 0;
            while let Some(i) = src[from..].find(mac) {
                let at = from + i;
                from = at + mac.len();
                if src[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let line = src[..at].matches('\n').count() + 1;
                let mut rest = &src[from..];
                let count = if mac == "trn!(" {
                    // Anzahl überspringen: bis zum ersten Literal
                    match rest.find('"') {
                        Some(q) => rest = &rest[q..],
                        None => continue,
                    }
                    2
                } else {
                    1
                };
                for _ in 0..count {
                    rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
                    if !rest.starts_with('"') {
                        break;
                    }
                    match read_literal(rest) {
                        Some((k, r)) => {
                            keys.push((k, line));
                            rest = r;
                        }
                        None => break,
                    }
                }
            }
        }
        keys
    }

    fn placeholders(s: &str) -> Vec<String> {
        let mut v: Vec<String> = s.replace("{{", "").replace("}}", "").split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n.to_string())).collect();
        v.sort();
        v.dedup();
        v
    }

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn scanner_reads_literals() {
        let src = "let a = tr!(\"Ein \\\"Text\\\"\");\nlet b = trn!(x.len(), \"{n} Foto\", \"{n} Fotos\", n = 1);\nconst C: &str = tk!(\"Lang \\\n        weiter\");\nlet d = str!(\"nein\");";
        let keys: Vec<String> = keys_in(src).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, vec!["Ein \"Text\"", "{n} Foto", "{n} Fotos", "Lang weiter"]);
    }

    /// Jeder im Code verwendete Schlüssel braucht einen englischen Eintrag mit denselben
    /// Platzhaltern; Tabellen dürfen sich nicht widersprechen. Nicht mehr verwendete Einträge
    /// werden nur gemeldet.
    #[test]
    fn all_keys_translated() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates");
        let mut files = Vec::new();
        for c in std::fs::read_dir(crates).expect("crates lesen").flatten() {
            rust_files(&c.path().join("src"), &mut files);
        }
        let mut en: HashMap<String, (String, &str)> = HashMap::new();
        let mut problems = Vec::new();
        for (name, text) in TABLES {
            for (de, e) in parse_table(text) {
                if let Some((old, from)) = en.get(de.as_ref())
                    && old != e.as_ref()
                {
                    problems.push(format!("{name}: {de:?} widerspricht {from}"));
                }
                en.insert(de.into_owned(), (e.into_owned(), name));
            }
        }
        let mut used = HashSet::new();
        for f in &files {
            if f.ends_with("i18n.rs") {
                continue;
            }
            let src = std::fs::read_to_string(f).expect("Quelltext lesen");
            for (k, line) in keys_in(&src) {
                let short = f.strip_prefix(crates).unwrap_or(f).display().to_string();
                match en.get(&k) {
                    None => problems.push(format!("{short}:{line}: fehlt {k:?}")),
                    Some((e, _)) if placeholders(e) != placeholders(&k) => problems.push(format!("{short}:{line}: Platzhalter passen nicht: {k:?} → {e:?}")),
                    _ => {}
                }
                used.insert(k);
            }
        }
        // Schlüssel aus i18n.rs selbst
        used.insert("Automatisch (Systemsprache)".into());
        if !en.contains_key("Automatisch (Systemsprache)") {
            problems.push("i18n.rs: fehlt \"Automatisch (Systemsprache)\"".into());
        }
        let unused = en.keys().filter(|k| !used.contains(*k)).count();
        if unused > 0 {
            println!("{unused} Einträge in den Tabellen werden nicht mehr verwendet");
        }
        problems.sort();
        problems.dedup();
        assert!(problems.is_empty(), "{} Probleme mit Übersetzungen:\n{}", problems.len(), problems.join("\n"));
    }
}
