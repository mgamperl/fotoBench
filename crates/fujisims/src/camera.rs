//! Benutzerprofile (C1–C7) einer Fujifilm-Kamera lesen und schreiben.
//!
//! Die Kamera zeigt ihre Profile über USB im Modus „USB RAW-KONV./BACKUP-WIEDERH.“ als
//! PTP-Geräteeigenschaften: `D18C` wählt den Speicherplatz, `D18D` ist sein Name, `D190` bis
//! `D1A2` sind die Bildeinstellungen. Fujifilm dokumentiert das nicht; die Bedeutung der Werte
//! stammt aus den Projekten fujifilm-ptp-recipes, fujifilm-ptp-reference und filmkit.
//!
//! Dieses Modul kennt nur [`Link`] (Eigenschaft lesen/schreiben); die USB-Verbindung steckt in
//! `wpd`, für Tests und Bildschirmfotos gibt es [`Demo`].
//!
//! Sicherheit beim Schreiben ([`write_slot`]): Der Platz wird frisch gelesen und mit dem Stand
//! verglichen, den der Nutzer bestätigt hat, dann gesichert, erst danach geändert und zum
//! Schluss zurückgelesen. Nur bekannte Eigenschaften mit geprüften Werten werden geschrieben.
//! Der gewählte Speicherplatz bleibt in der Kamera erhalten und wird am Ende zurückgestellt.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use fotocore::fuji_look::{self, Recipe, WB_KELVIN};
use fotocore::tr;
use serde::{Deserialize, Serialize};

const MODE: u16 = 0xD16E;
/// Wert von [`MODE`] im Modus „USB RAW-KONV./BACKUP-WIEDERH.“
const MODE_RAW_CONV: u16 = 6;
const SELECT: u16 = 0xD18C;
const NAME: u16 = 0xD18D;
const DR: u16 = 0xD190;
const DR_PRIORITY: u16 = 0xD191;
const FILM: u16 = 0xD192;
const MONO_WC: u16 = 0xD193;
const MONO_MG: u16 = 0xD194;
const GRAIN: u16 = 0xD195;
const CHROME: u16 = 0xD196;
const FX_BLUE: u16 = 0xD197;
const SMOOTH_SKIN: u16 = 0xD198;
const WB: u16 = 0xD199;
const WB_RED: u16 = 0xD19A;
const WB_BLUE: u16 = 0xD19B;
const KELVIN: u16 = 0xD19C;
const HIGHLIGHT: u16 = 0xD19D;
const SHADOW: u16 = 0xD19E;
const COLOR: u16 = 0xD19F;
const SHARPNESS: u16 = 0xD1A0;
const NOISE: u16 = 0xD1A1;
const CLARITY: u16 = 0xD1A2;
/// Gelesene Eigenschaften je Platz. `D18E`, `D18F`, `D1A3`, `D1A4` (Bildgröße, Qualität,
/// Objektivkorrektur, Farbraum) nur für die Sicherung – sie gehören nicht zum Look.
const READ: [u16; 24] = [
    NAME, 0xD18E, 0xD18F, DR, DR_PRIORITY, FILM, MONO_WC, MONO_MG, GRAIN, CHROME, FX_BLUE, SMOOTH_SKIN, WB, WB_RED, WB_BLUE, KELVIN, HIGHLIGHT, SHADOW, COLOR,
    SHARPNESS, NOISE, CLARITY, 0xD1A3, 0xD1A4,
];
const DR_AUTO: u16 = 0xFFFF;
/// Längster Profilname, den die Kameras annehmen
pub const NAME_MAX: usize = 25;

const NOT_SUPPORTED: u16 = 0x200A;
const INVALID_VALUE: u16 = 0x201C;
const BUSY: u16 = 0x2019;

/// Fehler einer einzelnen Anfrage.
#[derive(Debug)]
pub enum LinkError {
    /// Die Kamera hat mit diesem PTP-Code abgelehnt
    Refused(u16),
    /// Verbindung gestört
    Broken(anyhow::Error),
}

impl From<LinkError> for anyhow::Error {
    fn from(e: LinkError) -> anyhow::Error {
        match e {
            LinkError::Refused(c) => anyhow::anyhow!("{}", tr!("Die Kamera hat die Anfrage abgelehnt (Code {code})", code = format!("{c:04X}"))),
            LinkError::Broken(e) => e,
        }
    }
}

/// Verbindung zur Kamera: einzelne Geräteeigenschaften.
pub trait Link {
    fn model(&self) -> String;
    fn get(&mut self, prop: u16) -> Result<Vec<u8>, LinkError>;
    fn set(&mut self, prop: u16, data: &[u8]) -> Result<(), LinkError>;
    /// Der Kamera Zeit lassen (nach dem Wechsel des Speicherplatzes, bei „beschäftigt“)
    fn pause(&self, t: Duration) {
        std::thread::sleep(t);
    }
}

/// Ein Speicherplatz, wie er in der Kamera steht.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    /// 1 = C1
    pub number: u16,
    pub name: String,
    pub recipe: Recipe,
    /// Rohwerte aller gelesenen Eigenschaften
    pub raw: BTreeMap<u16, Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    pub model: String,
    pub slots: Vec<Slot>,
}

/// Ergebnis von [`write_slot`].
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// Stand nach dem Schreiben, zurückgelesen
    pub slot: Slot,
    /// Einstellungen, die in der Kamera nicht so stehen wie gewünscht
    pub problems: Vec<&'static str>,
}

// ---------------------------------------------------------------------------
// Werte umrechnen
// ---------------------------------------------------------------------------

/// Rauschreduzierung −4 … +4: die Kamera benutzt eigene Kennzahlen.
const NOISE_CODES: [u16; 9] = [0x8000, 0x7000, 0x4000, 0x3000, 0x2000, 0x1000, 0x0000, 0x6000, 0x5000];

fn num(v: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes([*v.first()?, *v.get(1)?]))
}

/// Gleichbedeutende Werte vereinheitlichen, damit der Vergleich stimmt.
fn canonical(prop: u16, v: u16) -> u16 {
    match (prop, v) {
        // 6 und 7 heißen „aus, zuletzt stark/groß“
        (GRAIN, 0 | 6 | 7) => 1,
        (DR, 0) => DR_AUTO,
        (CHROME | FX_BLUE | SMOOTH_SKIN, 0) => 1,
        _ => v,
    }
}

fn same(prop: u16, a: &[u8], b: &[u8]) -> bool {
    if prop == NAME {
        return decode_name(a) == decode_name(b);
    }
    match (num(a), num(b)) {
        (Some(x), Some(y)) => canonical(prop, x) == canonical(prop, y),
        _ => a == b,
    }
}

fn decode_name(v: &[u8]) -> String {
    let n = usize::from(v.first().copied().unwrap_or(0));
    let units: Vec<u16> = v.get(1..).unwrap_or(&[]).chunks_exact(2).take(n).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&units).trim().to_string()
}

fn encode_name(name: &str) -> Vec<u8> {
    let name = camera_name(name);
    if name.is_empty() {
        return vec![0];
    }
    let mut v = vec![name.len() as u8 + 1];
    v.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    v
}

/// Name, wie ihn die Kamera darstellen kann: nur ASCII, höchstens [`NAME_MAX`] Zeichen.
pub fn camera_name(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().chars() {
        match c {
            'ä' => s.push_str("ae"),
            'ö' => s.push_str("oe"),
            'ü' => s.push_str("ue"),
            'Ä' => s.push_str("Ae"),
            'Ö' => s.push_str("Oe"),
            'Ü' => s.push_str("Ue"),
            'ß' => s.push_str("ss"),
            'á' | 'à' | 'â' => s.push('a'),
            'é' | 'è' | 'ê' => s.push('e'),
            '–' | '—' => s.push('-'),
            '’' | '‘' => s.push('\''),
            ' '..='~' => s.push(c),
            _ => {}
        }
    }
    s.truncate(NAME_MAX);
    s.trim_end().to_string()
}

fn decode(raw: &BTreeMap<u16, Vec<u8>>) -> Recipe {
    let get = |p: u16| raw.get(&p).and_then(|v| num(v)).map(|v| canonical(p, v));
    let dial = |p: u16| get(p).unwrap_or(0) as i16;
    let level = |p: u16| get(p).map_or(0, |v| v.saturating_sub(1).min(2) as u8);
    let shift = |p: u16| dial(p).clamp(-9, 9) as i8;
    Recipe {
        film: get(FILM).unwrap_or(1),
        grain: get(GRAIN).map_or(1, |v| v.clamp(1, 5) as u8),
        chrome: level(CHROME),
        fx_blue: level(FX_BLUE),
        smooth_skin: level(SMOOTH_SKIN),
        wb: get(WB).unwrap_or(2),
        kelvin: get(KELVIN).unwrap_or(0),
        wb_red: shift(WB_RED),
        wb_blue: shift(WB_BLUE),
        dr: get(DR).map_or(100, |v| if v == DR_AUTO { 0 } else { v }),
        dr_priority: match get(DR_PRIORITY) {
            Some(0x8000) => 3,
            Some(v @ 1..=2) => v as u8,
            _ => 0,
        },
        highlight: dial(HIGHLIGHT),
        shadow: dial(SHADOW),
        color: dial(COLOR),
        sharpness: dial(SHARPNESS),
        clarity: dial(CLARITY),
        noise: get(NOISE).and_then(|v| NOISE_CODES.iter().position(|c| *c == v)).map_or(0, |i| i as i8 - 4),
        mono_wc: dial(MONO_WC),
        mono_mg: dial(MONO_MG),
    }
}

/// Prüft, ob die Kamera diese Einstellungen überhaupt kennen kann.
pub fn validate(r: &Recipe) -> Result<()> {
    if !fuji_look::FILMS.iter().any(|f| f.0 == r.film) {
        bail!("{}", tr!("Die Filmsimulation {name} lässt sich nicht über USB einstellen", name = fuji_look::film_name(r.film)));
    }
    if !fuji_look::WHITE_BALANCES.iter().any(|w| w.0 == r.wb) {
        bail!("{}", tr!("Unbekannter Weißabgleich"));
    }
    if r.wb == WB_KELVIN && !(2500..=10000).contains(&r.kelvin) {
        bail!("{}", tr!("Die Farbtemperatur muss zwischen 2500 und 10000 K liegen"));
    }
    if r.dr_priority == 0 && !matches!(r.dr, 0 | 100 | 200 | 400) {
        bail!("{}", tr!("Als Dynamikbereich gehen nur Automatik, 100, 200 und 400"));
    }
    if r.dr_priority == fuji_look::DR_PRIORITY_ON {
        bail!("{}", tr!("Bitte zuerst die Stufe der Priorität Dynamikbereich wählen: Das Foto verrät nur, dass sie eingeschaltet war"));
    }
    let ok = [
        (r.highlight, -20, 40),
        (r.shadow, -20, 40),
        (r.color, -40, 40),
        (r.sharpness, -40, 40),
        (r.clarity, -50, 50),
        (r.mono_wc, -180, 180),
        (r.mono_mg, -180, 180),
        (r.noise.into(), -4, 4),
        (r.wb_red.into(), -9, 9),
        (r.wb_blue.into(), -9, 9),
    ]
    .iter()
    .all(|(v, lo, hi)| (lo..=hi).contains(&v));
    if !ok || !(1..=5).contains(&r.grain) || r.chrome > 2 || r.fx_blue > 2 || r.smooth_skin > 2 || r.dr_priority > 3 {
        bail!("{}", tr!("Ein Reglerwert liegt außerhalb des Bereichs der Kamera"));
    }
    Ok(())
}

/// Zu schreibende Eigenschaften in der Reihenfolge, die die Kamera verlangt. Was beim
/// gewählten Film oder bei eingeschalteter Priorität Dynamikbereich wirkungslos ist, lehnt sie
/// ab, es fehlt also hier. `restore`: Sicherung zurückspielen, dann auch die von der Priorität
/// verdeckten Werte (sie werden vor dem Einschalten geschrieben).
fn plan(r: &Recipe, name: &str, restore: bool) -> Vec<(u16, Vec<u8>)> {
    let mut v: Vec<(u16, u16)> = Vec::new();
    let tones = r.dr_priority == 0 || restore;
    let mono = fuji_look::is_mono(r.film);
    if tones {
        v.push((DR, if r.dr == 0 { DR_AUTO } else { r.dr }));
    }
    v.push((FILM, r.film));
    if mono && r.film != 0x0A {
        v.extend([(MONO_WC, r.mono_wc as u16), (MONO_MG, r.mono_mg as u16)]);
    }
    v.push((GRAIN, r.grain.into()));
    if !mono {
        v.extend([(CHROME, u16::from(r.chrome) + 1), (FX_BLUE, u16::from(r.fx_blue) + 1)]);
    }
    v.extend([(SMOOTH_SKIN, u16::from(r.smooth_skin) + 1), (WB, r.wb)]);
    if r.wb == WB_KELVIN {
        v.push((KELVIN, r.kelvin));
    }
    v.extend([(WB_RED, i16::from(r.wb_red) as u16), (WB_BLUE, i16::from(r.wb_blue) as u16)]);
    if tones {
        v.extend([(HIGHLIGHT, r.highlight as u16), (SHADOW, r.shadow as u16)]);
    }
    if !mono {
        v.push((COLOR, r.color as u16));
    }
    v.extend([(SHARPNESS, r.sharpness as u16), (NOISE, NOISE_CODES[(r.noise.clamp(-4, 4) + 4) as usize]), (CLARITY, r.clarity as u16)]);
    v.push((DR_PRIORITY, if r.dr_priority == 3 { 0x8000 } else { r.dr_priority.into() }));
    let mut out: Vec<(u16, Vec<u8>)> = v.into_iter().map(|(p, x)| (p, x.to_le_bytes().to_vec())).collect();
    if restore || !camera_name(name).is_empty() {
        out.push((NAME, encode_name(name)));
    }
    out
}

fn label(prop: u16) -> &'static str {
    match prop {
        NAME => tr!("Name"),
        DR => tr!("Dynamikbereich"),
        DR_PRIORITY => tr!("Priorität Dynamikbereich"),
        FILM => tr!("Filmsimulation"),
        MONO_WC | MONO_MG => tr!("Monochrome Farbe"),
        GRAIN => tr!("Körnung"),
        CHROME => tr!("Farbe Chrom"),
        FX_BLUE => tr!("Farbe Chrom FX Blau"),
        SMOOTH_SKIN => tr!("Haut glätten"),
        WB | KELVIN => tr!("Weißabgleich"),
        WB_RED | WB_BLUE => tr!("WB-Verschiebung"),
        HIGHLIGHT => tr!("Lichter"),
        SHADOW => tr!("Schatten (Tonwert)"),
        COLOR => tr!("Farbe (Sättigung)"),
        SHARPNESS => tr!("Schärfe"),
        NOISE => tr!("Rauschreduzierung"),
        _ => tr!("Klarheit"),
    }
}

// ---------------------------------------------------------------------------
// Ablauf
// ---------------------------------------------------------------------------

/// Anfrage wiederholen, solange die Kamera „beschäftigt“ meldet.
fn retry<T>(link: &mut dyn Link, mut f: impl FnMut(&mut dyn Link) -> Result<T, LinkError>) -> Result<T, LinkError> {
    for _ in 0..10 {
        match f(link) {
            Err(LinkError::Refused(BUSY)) => link.pause(Duration::from_millis(200)),
            r => return r,
        }
    }
    f(link)
}

/// Wert lesen; `None`, wenn diese Kamera die Eigenschaft nicht hat.
fn get(link: &mut dyn Link, prop: u16) -> Result<Option<Vec<u8>>> {
    match retry(link, |l| l.get(prop)) {
        Ok(v) => Ok(Some(v)),
        Err(LinkError::Refused(NOT_SUPPORTED | INVALID_VALUE)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn check_mode(link: &mut dyn Link) -> Result<()> {
    if get(link, MODE)?.and_then(|v| num(&v)) != Some(MODE_RAW_CONV) {
        bail!("{}", tr!("Die Kamera ist nicht im richtigen USB-Modus. Im Kameramenü unter „Netzwerk/USB-Einstellung“ den Verbindungsmodus auf „USB RAW-KONV./BACKUP-WIEDERH.“ stellen und das Kabel neu anstecken."));
    }
    Ok(())
}

/// Speicherplatz wählen; `false`, wenn es ihn nicht gibt.
fn select(link: &mut dyn Link, n: u16) -> Result<bool> {
    match retry(link, |l| l.set(SELECT, &n.to_le_bytes())) {
        Ok(()) => {}
        Err(LinkError::Refused(NOT_SUPPORTED | INVALID_VALUE)) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    // Ohne Pause liefern manche Kameras noch die Werte des vorigen Platzes
    link.pause(Duration::from_millis(100));
    Ok(get(link, SELECT)?.and_then(|v| num(&v)) == Some(n))
}

/// Führt `f` aus und stellt danach – auch nach einem Fehler – den vorher gewählten Platz ein.
fn keep_selection<T>(link: &mut dyn Link, f: impl FnOnce(&mut dyn Link) -> Result<T>) -> Result<T> {
    let Some(old) = get(link, SELECT)? else { bail!("{}", tr!("Diese Kamera bietet ihre Profile nicht über USB an")) };
    let r = f(link);
    if let Err(e) = retry(link, |l| l.set(SELECT, &old)) {
        log::warn!("Gewählten Speicherplatz zurückstellen: {:#}", anyhow::Error::from(e));
    }
    r
}

fn read_slot(link: &mut dyn Link, number: u16) -> Result<Slot> {
    let mut raw = BTreeMap::new();
    for p in READ {
        if let Some(v) = get(link, p)? {
            raw.insert(p, v);
        }
    }
    if !raw.contains_key(&FILM) {
        bail!("{}", tr!("Diese Kamera bietet ihre Profile nicht über USB an"));
    }
    let hex: Vec<String> = raw.iter().map(|(p, v)| format!("{p:04X}={}", to_hex(v))).collect();
    log::info!("C{number}: {}", hex.join(" "));
    Ok(Slot { number, name: raw.get(&NAME).map(|v| decode_name(v)).unwrap_or_default(), recipe: decode(&raw), raw })
}

/// Liest alle Speicherplätze. `step(n)` meldet den Fortschritt; `false` bricht ab.
pub fn read_all(link: &mut dyn Link, mut step: impl FnMut(u16) -> bool) -> Result<Camera> {
    check_mode(link)?;
    let model = link.model();
    let slots = keep_selection(link, |link| {
        let mut slots = Vec::new();
        // Je nach Modell 4, 6 oder 7 Plätze: weiter, bis die Kamera ablehnt
        for n in 1..=7 {
            if !step(n) {
                bail!("{}", tr!("Abgebrochen"));
            }
            if !select(link, n)? {
                break;
            }
            slots.push(read_slot(link, n)?);
        }
        Ok(slots)
    })?;
    if slots.is_empty() {
        bail!("{}", tr!("Diese Kamera bietet ihre Profile nicht über USB an"));
    }
    Ok(Camera { model, slots })
}

/// Überschreibt den Platz `expected.number` mit `target`. `expected` ist der Stand, den der
/// Nutzer beim Bestätigen gesehen hat; steht inzwischen etwas anderes in der Kamera, bricht
/// die Funktion ab. `backup` bekommt den alten Stand; scheitert es, wird nichts geschrieben.
pub fn write_slot(link: &mut dyn Link, expected: &Slot, target: &Recipe, name: &str, restore: bool, backup: impl FnOnce(&Slot) -> Result<()>) -> Result<Report> {
    validate(target)?;
    check_mode(link)?;
    let n = expected.number;
    keep_selection(link, |link| {
        if !select(link, n)? {
            bail!("{}", tr!("Speicherplatz C{n} lässt sich nicht wählen", n));
        }
        let before = read_slot(link, n)?;
        if before.raw != expected.raw {
            bail!("{}", tr!("C{n} hat sich in der Kamera inzwischen geändert. Bitte die Profile neu lesen – es wurde nichts geschrieben.", n));
        }
        backup(&before)?;
        let steps = plan(target, name, restore);
        if before.recipe.dr_priority != 0 && (target.dr_priority == 0 || restore) {
            // Solange die Priorität an ist, lehnt die Kamera Dynamikbereich und Tonwerte ab
            write_value(link, DR_PRIORITY, &0u16.to_le_bytes())?;
        }
        for (p, v) in &steps {
            // Frisch lesen: Ein anderer Film kann abhängige Werte schon verändert haben
            if get(link, *p)?.is_some_and(|cur| !same(*p, &cur, v)) {
                write_value(link, *p, v)?;
            }
        }
        let slot = read_slot(link, n)?;
        let mut problems: Vec<&'static str> = Vec::new();
        for (p, v) in &steps {
            let ok = match slot.raw.get(p) {
                Some(cur) => same(*p, cur, v),
                // Einstellung, die dieses Modell nicht hat: nur schade, wenn sie gebraucht wird
                None => is_neutral(*p, v),
            };
            if !ok && !problems.contains(&label(*p)) {
                problems.push(label(*p));
            }
        }
        Ok(Report { slot, problems })
    })
}

/// Einen Wert schreiben. Lehnt die Kamera ihn ab, geht es weiter – der Vergleich am Schluss
/// meldet ihn. Nur eine gestörte Verbindung ist ein Fehler.
fn write_value(link: &mut dyn Link, prop: u16, v: &[u8]) -> Result<()> {
    match retry(link, |l| l.set(prop, v)) {
        Ok(()) => log::info!("{prop:04X} := {}", to_hex(v)),
        Err(LinkError::Refused(c)) => log::warn!("{prop:04X} := {} abgelehnt ({c:04X})", to_hex(v)),
        Err(e) => return Err(anyhow::Error::from(e)).context(tr!("Schreiben abgebrochen – der alte Stand liegt in den Sicherungen")),
    }
    Ok(())
}

fn is_neutral(prop: u16, v: &[u8]) -> bool {
    let neutral = match prop {
        NAME => return decode_name(v).is_empty(),
        GRAIN | CHROME | FX_BLUE | SMOOTH_SKIN => 1,
        NOISE => NOISE_CODES[4],
        DR => 100,
        _ => 0,
    };
    num(v) == Some(neutral)
}

// ---------------------------------------------------------------------------
// Sicherungen
// ---------------------------------------------------------------------------

/// Sicherung eines Speicherplatzes vor dem Überschreiben (eine JSON-Datei je Vorgang).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub camera: String,
    /// Ortszeit `JJJJ-MM-TT HH:MM:SS`
    pub when: String,
    pub slot: u16,
    pub name: String,
    /// Rohwerte: Eigenschaft → Bytes, beides hexadezimal
    values: BTreeMap<String, String>,
}

fn to_hex(v: &[u8]) -> String {
    v.iter().map(|b| format!("{b:02X}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) || !b.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// `%APPDATA%\fotoSync\fuji-backup`
pub fn backup_dir() -> PathBuf {
    fotocore::paths::app_dir().join("fuji-backup")
}

impl Backup {
    pub fn recipe(&self) -> Recipe {
        let raw = self.values.iter().filter_map(|(p, v)| Some((u16::from_str_radix(p, 16).ok()?, from_hex(v)?))).collect();
        decode(&raw)
    }
}

/// Legt eine Sicherung an; überschreibt nie eine vorhandene.
pub fn save_backup(dir: &Path, camera: &str, slot: &Slot) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let now = chrono::Local::now();
    let b = Backup {
        camera: camera.to_string(),
        when: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        slot: slot.number,
        name: slot.name.clone(),
        values: slot.raw.iter().map(|(p, v)| (format!("{p:04X}"), to_hex(v))).collect(),
    };
    let text = serde_json::to_string_pretty(&b)?;
    for i in 0..100 {
        let extra = if i == 0 { String::new() } else { format!("-{i}") };
        let path = dir.join(format!("{}-C{}{extra}.json", now.format("%Y%m%d-%H%M%S"), slot.number));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(text.as_bytes()).and_then(|()| f.sync_all()).with_context(|| format!("{} schreiben", path.display()))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("{} schreiben", path.display())),
        }
    }
    bail!("Kein freier Dateiname in {}", dir.display())
}

/// Vorhandene Sicherungen, neueste zuerst. Unlesbare Dateien fehlen.
pub fn list_backups(dir: &Path) -> Vec<Backup> {
    let mut v: Vec<Backup> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .collect();
    v.sort_by(|a, b| b.when.cmp(&a.when));
    v
}

// ---------------------------------------------------------------------------
// Nachgebaute Kamera
// ---------------------------------------------------------------------------

/// Nachgebaute Kamera für Tests und Bildschirmfotos. Verhält sich wie beschrieben: lehnt
/// Farbwerte bei Schwarzweiß und Tonwerte bei eingeschalteter Priorität ab.
pub struct Demo {
    pub mode: u16,
    pub selected: u16,
    pub slots: Vec<BTreeMap<u16, Vec<u8>>>,
    /// Diese Eigenschaft wird beim Schreiben abgelehnt bzw. trennt die Verbindung
    pub refuse: Option<u16>,
    pub unplug_at: Option<u16>,
    pub busy: u32,
    pub writes: Vec<(u16, u16)>,
}

impl Demo {
    pub fn new(profiles: &[(&str, Recipe)]) -> Demo {
        let slots = profiles
            .iter()
            .map(|(name, r)| {
                let mut m: BTreeMap<u16, Vec<u8>> = READ.iter().map(|p| (*p, vec![0, 0])).collect();
                m.extend(plan(r, name, true));
                m
            })
            .collect();
        Demo { mode: MODE_RAW_CONV, selected: 2, slots, refuse: None, unplug_at: None, busy: 0, writes: Vec::new() }
    }
}

impl Link for Demo {
    fn model(&self) -> String {
        "X-Demo".into()
    }

    fn get(&mut self, prop: u16) -> Result<Vec<u8>, LinkError> {
        match prop {
            MODE => Ok(self.mode.to_le_bytes().to_vec()),
            SELECT => Ok(self.selected.to_le_bytes().to_vec()),
            _ => self.slots[usize::from(self.selected) - 1].get(&prop).cloned().ok_or(LinkError::Refused(NOT_SUPPORTED)),
        }
    }

    fn set(&mut self, prop: u16, data: &[u8]) -> Result<(), LinkError> {
        if self.busy > 0 {
            self.busy -= 1;
            return Err(LinkError::Refused(BUSY));
        }
        if self.unplug_at == Some(prop) {
            return Err(LinkError::Broken(anyhow::anyhow!("getrennt")));
        }
        if prop == SELECT {
            let n = num(data).unwrap_or(0);
            if n == 0 || usize::from(n) > self.slots.len() {
                return Err(LinkError::Refused(NOT_SUPPORTED));
            }
            self.selected = n;
            return Ok(());
        }
        let n = self.selected;
        let slot = &mut self.slots[usize::from(n) - 1];
        let val = |p: u16| slot.get(&p).and_then(|v| num(v)).unwrap_or(0);
        let mono = fuji_look::is_mono(val(FILM));
        let blocked = match prop {
            DR | HIGHLIGHT | SHADOW => val(DR_PRIORITY) != 0,
            COLOR | CHROME | FX_BLUE => mono,
            MONO_WC | MONO_MG => !mono,
            _ => false,
        };
        if !slot.contains_key(&prop) {
            return Err(LinkError::Refused(NOT_SUPPORTED));
        }
        if blocked || self.refuse == Some(prop) {
            return Err(LinkError::Refused(INVALID_VALUE));
        }
        slot.insert(prop, data.to_vec());
        self.writes.push((n, prop));
        Ok(())
    }

    fn pause(&self, _: Duration) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color() -> Recipe {
        Recipe { film: 0x11, grain: 5, chrome: 2, fx_blue: 1, wb: WB_KELVIN, kelvin: 5600, wb_red: 2, wb_blue: -5, dr: 400, highlight: -15, shadow: 10, color: 40, sharpness: -20, noise: -4, clarity: -30, ..Recipe::default() }
    }

    fn mono() -> Recipe {
        Recipe { film: 0x0E, mono_wc: 20, mono_mg: -10, dr: 0, noise: 3, smooth_skin: 2, ..Recipe::default() }
    }

    fn priority() -> Recipe {
        Recipe { film: 0x14, dr_priority: 3, dr: 0, ..Recipe::default() }
    }

    fn demo() -> Demo {
        Demo::new(&[("Strasse", color()), ("SW", mono()), ("Reise", priority()), ("", Recipe::default())])
    }

    fn read(d: &mut Demo) -> Camera {
        read_all(d, |_| true).unwrap()
    }

    #[test]
    fn reads_all_slots_and_restores_selection() {
        let mut d = demo();
        let c = read(&mut d);
        assert_eq!(c.slots.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Strasse", "SW", "Reise", ""]);
        assert_eq!(c.slots[0].recipe.normalized(), color());
        assert_eq!(c.slots[1].recipe.normalized(), mono());
        assert_eq!(c.slots[2].recipe.normalized(), priority().normalized());
        assert_eq!(d.selected, 2);
        assert!(d.writes.is_empty(), "Lesen ändert nichts");
        assert!(read_all(&mut d, |n| n < 3).is_err());
        assert_eq!(d.selected, 2, "auch nach dem Abbrechen");
    }

    #[test]
    fn wrong_usb_mode_is_reported() {
        let mut d = demo();
        d.mode = 5;
        let e = read_all(&mut d, |_| true).unwrap_err().to_string();
        assert!(e.contains("USB"), "{e}");
    }

    #[test]
    fn writes_every_kind_into_every_other() {
        for from in 0..4 {
            for target in [color(), mono(), priority(), Recipe { film: fuji_look::FILM_FORTE_CHROME, ..Recipe::default() }] {
                let mut d = demo();
                d.busy = 3;
                let c = read(&mut d);
                let others = d.slots.clone();
                let mut saved = None;
                let r = write_slot(&mut d, &c.slots[from], &target, "Größe – neu", false, |s| {
                    saved = Some(s.clone());
                    Ok(())
                })
                .unwrap();
                assert!(r.problems.is_empty(), "{:?}", r.problems);
                assert_eq!(r.slot.recipe.key(), target.key());
                assert_eq!(r.slot.name, "Groesse - neu");
                assert_eq!(saved.as_ref(), Some(&c.slots[from]));
                assert_eq!(d.selected, 2);
                for (i, o) in others.iter().enumerate().filter(|(i, _)| *i != from) {
                    assert_eq!(&d.slots[i], o, "andere Plätze unverändert");
                }
                assert!(d.writes.iter().all(|w| w.0 == from as u16 + 1 && !matches!(w.1, 0xD18E | 0xD18F | 0xD1A3 | 0xD1A4)));
            }
        }
    }

    #[test]
    fn unchanged_values_are_not_written() {
        let mut d = demo();
        let c = read(&mut d);
        write_slot(&mut d, &c.slots[0], &Recipe { color: 20, ..color() }, "Strasse", false, |_| Ok(())).unwrap();
        assert_eq!(d.writes, [(1, COLOR)]);
    }

    #[test]
    fn nothing_written_without_backup_or_on_changed_slot() {
        let mut d = demo();
        let c = read(&mut d);
        assert!(write_slot(&mut d, &c.slots[0], &mono(), "x", false, |_| bail!("Platte voll")).is_err());
        assert!(d.writes.is_empty());
        d.slots[0].insert(COLOR, vec![0, 0]);
        assert!(write_slot(&mut d, &c.slots[0], &mono(), "x", false, |_| Ok(())).is_err());
        assert!(validate(&Recipe { dr_priority: fuji_look::DR_PRIORITY_ON, ..Recipe::default() }).is_err());
        let bad = Recipe { film: 0x99, ..Recipe::default() };
        assert!(write_slot(&mut d, &c.slots[1], &bad, "x", false, |_| Ok(())).is_err());
        assert!(d.writes.is_empty());
    }

    #[test]
    fn refused_values_and_missing_settings_are_reported() {
        let mut d = demo();
        d.refuse = Some(DR);
        for s in &mut d.slots {
            s.remove(&CLARITY);
        }
        let c = read(&mut d);
        let r = write_slot(&mut d, &c.slots[3], &color(), "x", false, |_| Ok(())).unwrap();
        assert_eq!(r.problems, [label(DR), label(CLARITY)]);
        // ohne Klarheit im Rezept fehlt nichts
        let r = write_slot(&mut d, &c.slots[1], &Recipe { dr: 0, ..mono() }, "SW", false, |_| Ok(())).unwrap();
        assert!(r.problems.is_empty());
    }

    #[test]
    fn unplugged_camera_is_an_error_and_backup_restores() {
        let dir = std::env::temp_dir().join(format!("fujisims-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut d = demo();
        let c = read(&mut d);
        let orig = d.slots.clone();
        d.unplug_at = Some(SHARPNESS);
        for _ in 0..2 {
            // zwei Sicherungen in derselben Sekunde überschreiben sich nicht
            let now = read(&mut d);
            assert!(write_slot(&mut d, &now.slots[2], &color(), "neu", false, |s| save_backup(&dir, &c.model, s).map(|_| ())).is_err());
        }
        d.unplug_at = None;
        let b = list_backups(&dir);
        assert_eq!(b.len(), 2);
        let first = b.iter().find(|b| b.recipe().key() == priority().key()).expect("ursprünglicher Stand gesichert");
        let now = read(&mut d);
        let r = write_slot(&mut d, &now.slots[2], &first.recipe(), &first.name, true, |_| Ok(())).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        // Die Farbtemperatur nimmt die Kamera nur beim Kelvin-Abgleich an; sonst ist sie wirkungslos
        d.slots[2].insert(KELVIN, orig[2][&KELVIN].clone());
        assert_eq!(d.slots[2], orig[2], "Wert für Wert wie vorher");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_and_codes() {
        assert_eq!(decode_name(&encode_name("Kodak Portra 400")), "Kodak Portra 400");
        assert_eq!(decode_name(&[0]), "");
        assert_eq!(decode_name(&[1, 0, 0]), "");
        assert_eq!(camera_name("Ein sehr langer Name für ein Profil").len(), NAME_MAX);
        assert_eq!(camera_name("日本"), "");
        assert_eq!(canonical(GRAIN, 7), 1);
        assert_eq!(from_hex("0AFF"), Some(vec![10, 255]));
        assert_eq!(from_hex("0A1"), None);
    }
}
