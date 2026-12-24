//! Fuji-Looks: die Bildeinstellungen einer Aufnahme (Filmsimulation, Körnung, Weißabgleich …)
//! als Rezept, und die Sammlung benannter Profile.
//!
//! Die Kamera schreibt weder die Nummer des Speicherplatzes (C1–C7) noch dessen Namen in die
//! Bilder, aber jede einzelne Einstellung (MakerNote). Deshalb:
//!
//! * [`from_makernote`] liest das [`Recipe`] aus RAF/JPG/HIF. `exif_values` speichert dessen
//!   Schlüssel ([`Recipe::key`]) je Datei; gleiche Einstellungen = gleicher Schlüssel = ein Look.
//! * [`Collection`] ist die Sammlung benannter Profile (`looks.json` neben der Konfiguration,
//!   gemeinsam für fotoLib und fujiSims). Die Tabelle `look_names` ist nur ihr Spiegel für die
//!   Filter ([`sync_names`]).
//! * [`Collection::best_match`] findet das passende oder ein ähnliches Profil.
//! * [`parse_text`] liest ein kopiertes Rezept von einer Webseite.
//!
//! Werte stehen so, wie die Kamera sie auch über USB liefert (Filmsimulation, Weißabgleich);
//! Regler in Zehnteln, weil es halbe Stufen gibt.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::tr;

/// Bildeinstellungen einer Aufnahme bzw. eines Kameraprofils.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Recipe {
    /// Filmsimulation, siehe [`FILMS`]
    #[serde(deserialize_with = "read_film")]
    pub film: u16,
    /// Körnung: 1 aus, 2 schwach/klein, 3 stark/klein, 4 schwach/groß, 5 stark/groß
    pub grain: u8,
    /// Farbe Chrom-Effekt, Farbe Chrom FX Blau, Haut glätten: 0 aus, 1 schwach, 2 stark
    pub chrome: u8,
    pub fx_blue: u8,
    pub smooth_skin: u8,
    /// Weißabgleich, siehe [`WHITE_BALANCES`]
    pub wb: u16,
    /// Farbtemperatur, nur bei [`WB_KELVIN`]
    pub kelvin: u16,
    pub wb_red: i8,
    pub wb_blue: i8,
    /// Dynamikbereich in Prozent (0 = Automatik)
    pub dr: u16,
    /// Priorität Dynamikbereich: 0 aus, 1 schwach, 2 stark, 3 Automatik, 4 = [`DR_PRIORITY_ON`]
    pub dr_priority: u8,
    /// Regler in Zehnteln (−20 = −2)
    pub highlight: i16,
    pub shadow: i16,
    pub color: i16,
    pub sharpness: i16,
    pub clarity: i16,
    /// Rauschreduzierung −4 … +4
    pub noise: i8,
    /// Monochrome Farbe warm/kalt und grün/magenta (Zehntel)
    pub mono_wc: i16,
    pub mono_mg: i16,
}

impl Default for Recipe {
    fn default() -> Recipe {
        Recipe {
            film: 1,
            grain: 1,
            chrome: 0,
            fx_blue: 0,
            smooth_skin: 0,
            wb: 2,
            kelvin: 0,
            wb_red: 0,
            wb_blue: 0,
            dr: 100,
            dr_priority: 0,
            highlight: 0,
            shadow: 0,
            color: 0,
            sharpness: 0,
            clarity: 0,
            noise: 0,
            mono_wc: 0,
            mono_mg: 0,
        }
    }
}

/// Priorität Dynamikbereich ein, Stufe unbekannt: Die X-T6 schreibt nur das in die Datei.
pub const DR_PRIORITY_ON: u8 = 4;

/// Seit der X-T6; Wert dort über USB ausgelesen.
pub const FILM_FORTE_CHROME: u16 = 0x15;

/// Vorläufiger Wert von Forte Chrome, bevor der USB-Wert bekannt war. Er kann noch in
/// `looks.json` und in der Datenbank stehen.
const OLD_FORTE_CHROME: u16 = 0xFC00;

fn current_film(film: u16) -> u16 {
    if film == OLD_FORTE_CHROME { FILM_FORTE_CHROME } else { film }
}

fn read_film<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
    u16::deserialize(d).map(current_film)
}

/// Filmsimulationen (Wert wie über USB). Namen von Fujifilm, in jeder Sprache gleich.
pub const FILMS: &[(u16, &str)] = &[
    (0x01, "Provia"),
    (0x02, "Velvia"),
    (0x03, "Astia"),
    (0x0B, "Classic Chrome"),
    (0x14, "Reala Ace"),
    (0x04, "Pro Neg. Hi"),
    (0x05, "Pro Neg. Std"),
    (0x11, "Classic Neg."),
    (0x13, "Nostalgic Neg."),
    (0x10, "Eterna"),
    (0x12, "Eterna Bleach Bypass"),
    (FILM_FORTE_CHROME, "Forte Chrome"),
    (0x0C, "Acros"),
    (0x0D, "Acros+Ye"),
    (0x0E, "Acros+R"),
    (0x0F, "Acros+G"),
    (0x06, "Monochrome"),
    (0x07, "Monochrome+Ye"),
    (0x08, "Monochrome+R"),
    (0x09, "Monochrome+G"),
    (0x0A, "Sepia"),
];

pub const WB_KELVIN: u16 = 0x8007;

/// Weißabgleich-Arten (Wert wie über USB) mit neutralem Kurznamen.
pub const WHITE_BALANCES: &[(u16, &str)] = &[
    (0x0002, "Auto"),
    (0x8020, "Auto White"),
    (0x8021, "Auto Ambience"),
    (0x0004, "Daylight"),
    (0x8006, "Shade"),
    (0x8001, "Fluorescent 1"),
    (0x8002, "Fluorescent 2"),
    (0x8003, "Fluorescent 3"),
    (0x0006, "Incandescent"),
    (0x0008, "Underwater"),
    (WB_KELVIN, "Kelvin"),
    (0x8008, "Custom 1"),
    (0x8009, "Custom 2"),
    (0x800A, "Custom 3"),
];

pub const GRAINS: &[(u8, &str)] = &[(1, "Off"), (2, "Weak Small"), (3, "Strong Small"), (4, "Weak Large"), (5, "Strong Large")];

fn lookup<K: PartialEq + Copy>(list: &[(K, &'static str)], k: K) -> Option<&'static str> {
    list.iter().find(|(v, _)| *v == k).map(|(_, n)| *n)
}

pub fn film_name(film: u16) -> String {
    lookup(FILMS, film).map_or_else(|| format!("Film 0x{film:X}"), str::to_string)
}

/// Schwarzweiß- bzw. Sepia-Simulation: dort gibt es keine Farbregler.
pub fn is_mono(film: u16) -> bool {
    matches!(film, 0x06..=0x0A | 0x0C..=0x0F)
}

/// Weißabgleich in der Oberflächensprache.
pub fn wb_name(wb: u16) -> String {
    match wb {
        0x0002 => tr!("Automatisch").into(),
        0x8020 => tr!("Auto (Weißpriorität)").into(),
        0x8021 => tr!("Auto (Stimmungspriorität)").into(),
        0x0004 => tr!("Tageslicht").into(),
        0x8006 => tr!("Schatten").into(),
        0x8001 => tr!("Leuchtstoff 1").into(),
        0x8002 => tr!("Leuchtstoff 2").into(),
        0x8003 => tr!("Leuchtstoff 3").into(),
        0x0006 => tr!("Glühlampe").into(),
        0x0008 => tr!("Unterwasser").into(),
        WB_KELVIN => tr!("Farbtemperatur").into(),
        0x8008..=0x800A => tr!("Benutzerdefiniert {n}", n = wb - 0x8007),
        _ => format!("0x{wb:X}"),
    }
}

pub fn grain_name(g: u8) -> &'static str {
    match g {
        2 => tr!("schwach, klein"),
        3 => tr!("stark, klein"),
        4 => tr!("schwach, groß"),
        5 => tr!("stark, groß"),
        _ => tr!("aus"),
    }
}

/// Aus/schwach/stark (Farbe Chrom, FX Blau, Haut glätten).
pub fn level_name(l: u8) -> &'static str {
    match l {
        0 => tr!("aus"),
        1 => tr!("schwach"),
        _ => tr!("stark"),
    }
}

pub fn dr_priority_name(p: u8) -> &'static str {
    match p {
        0 => tr!("aus"),
        1 => tr!("schwach"),
        2 => tr!("stark"),
        DR_PRIORITY_ON => tr!("ein"),
        _ => tr!("Automatik"),
    }
}

/// Reglerwert in Zehnteln: „+2“, „-0.5“, „0“.
pub fn dial(tenths: i16) -> String {
    let sign = if tenths > 0 { "+" } else if tenths < 0 { "-" } else { "" };
    let a = tenths.unsigned_abs();
    if a.is_multiple_of(10) { format!("{sign}{}", a / 10) } else { format!("{sign}{}.{}", a / 10, a % 10) }
}

impl Recipe {
    /// Setzt wirkungslose Einstellungen auf den Standard (Farbe bei Schwarzweiß, Kelvin ohne
    /// Kelvin-Abgleich, Tonwerte bei Priorität Dynamikbereich), damit gleiche Looks gleich sind.
    pub fn normalized(&self) -> Recipe {
        let mut r = self.clone();
        if is_mono(r.film) {
            (r.color, r.chrome, r.fx_blue) = (0, 0, 0);
        } else {
            (r.mono_wc, r.mono_mg) = (0, 0);
        }
        if r.wb != WB_KELVIN {
            r.kelvin = 0;
        }
        if r.dr_priority != 0 {
            (r.dr, r.highlight, r.shadow) = (0, 0, 0);
        }
        r
    }

    /// Dauerhafter Schlüssel des Looks (steht in der Datenbank).
    pub fn key(&self) -> String {
        let r = self.normalized();
        let v: [i32; 19] = [
            r.film.into(),
            r.grain.into(),
            r.chrome.into(),
            r.fx_blue.into(),
            r.smooth_skin.into(),
            r.wb.into(),
            r.kelvin.into(),
            r.wb_red.into(),
            r.wb_blue.into(),
            r.dr.into(),
            r.dr_priority.into(),
            r.highlight.into(),
            r.shadow.into(),
            r.color.into(),
            r.sharpness.into(),
            r.clarity.into(),
            r.noise.into(),
            r.mono_wc.into(),
            r.mono_mg.into(),
        ];
        format!("1:{}", v.map(|x| x.to_string()).join(","))
    }

    /// Sind Dynamikbereich, Lichter und Schatten bekannt? Bei eingeschalteter Priorität
    /// Dynamikbereich verrät ein Foto sie nicht (dann alle 0), ein Kameraprofil schon.
    fn tones_known(&self) -> bool {
        self.dr_priority == 0 || (self.dr, self.highlight, self.shadow) != (0, 0, 0)
    }

    /// Schlüssel derselben Einstellungen mit anderen Werten für das, was nicht zum Look zählt.
    fn key_with(&self, dr_priority: u8, clarity: i16) -> String {
        Recipe { dr_priority, clarity, ..self.clone() }.key()
    }

    /// Umkehrung von [`Recipe::key`] (fotoLib übergibt den Look so an fujiSims).
    pub fn from_key(key: &str) -> Option<Recipe> {
        let v: Vec<i32> = key.strip_prefix("1:")?.split(',').map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let v: [i32; 19] = v.try_into().ok()?;
        Some(Recipe {
            film: current_film(v[0].try_into().ok()?),
            grain: v[1].try_into().ok()?,
            chrome: v[2].try_into().ok()?,
            fx_blue: v[3].try_into().ok()?,
            smooth_skin: v[4].try_into().ok()?,
            wb: v[5].try_into().ok()?,
            kelvin: v[6].try_into().ok()?,
            wb_red: v[7].try_into().ok()?,
            wb_blue: v[8].try_into().ok()?,
            dr: v[9].try_into().ok()?,
            dr_priority: v[10].try_into().ok()?,
            highlight: v[11].try_into().ok()?,
            shadow: v[12].try_into().ok()?,
            color: v[13].try_into().ok()?,
            sharpness: v[14].try_into().ok()?,
            clarity: v[15].try_into().ok()?,
            noise: v[16].try_into().ok()?,
            mono_wc: v[17].try_into().ok()?,
            mono_mg: v[18].try_into().ok()?,
        })
    }

    /// Kurzbeschreibung in einer Zeile, nur was vom Standard abweicht. Sprachneutral, denn sie
    /// steht als Filterwert für unbenannte Looks in der Datenbank.
    pub fn short(&self) -> String {
        let r = self.normalized();
        let mut p = vec![film_name(r.film)];
        match r.dr_priority {
            0 if r.dr == 0 => p.push("DR Auto".into()),
            0 if r.dr != 100 => p.push(format!("DR{}", r.dr)),
            0 => {}
            n => p.push(format!("DR-P {}", ["", "Weak", "Strong", "Auto", "On"][usize::from(n.min(DR_PRIORITY_ON))])),
        }
        if r.grain != 1 {
            p.push(format!("Grain {}", lookup(GRAINS, r.grain).unwrap_or("?")));
        }
        for (name, v) in [("CC", r.chrome), ("FXB", r.fx_blue), ("Skin", r.smooth_skin)] {
            if v > 0 {
                p.push(format!("{name} {}", if v == 1 { "Weak" } else { "Strong" }));
            }
        }
        let mut wb = match r.wb {
            WB_KELVIN => format!("{}K", r.kelvin),
            w => lookup(WHITE_BALANCES, w).map_or_else(|| format!("0x{w:X}"), str::to_string),
        };
        if (r.wb_red, r.wb_blue) != (0, 0) {
            wb.push_str(&format!(" R{:+} B{:+}", r.wb_red, r.wb_blue));
        }
        if wb != "Auto" {
            p.push(format!("WB {wb}"));
        }
        for (name, v) in [
            ("H", r.highlight),
            ("S", r.shadow),
            ("Col", r.color),
            ("Sh", r.sharpness),
            ("NR", i16::from(r.noise) * 10),
            ("Cl", r.clarity),
            ("WC", r.mono_wc),
            ("MG", r.mono_mg),
        ] {
            if v != 0 {
                p.push(format!("{name}{}", dial(v)));
            }
        }
        p.join(" · ")
    }

    /// Alle wirksamen Einstellungen als (Bezeichnung, Wert) in der Oberflächensprache.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let r = self.normalized();
        let mono = is_mono(r.film);
        let mut v = vec![(tr!("Filmsimulation"), film_name(r.film))];
        if r.dr_priority != 0 {
            v.push((tr!("Priorität Dynamikbereich"), dr_priority_name(r.dr_priority).into()));
        } else {
            v.push((tr!("Dynamikbereich"), if r.dr == 0 { tr!("Automatik").into() } else { format!("DR{}", r.dr) }));
        }
        v.push((tr!("Körnung"), grain_name(r.grain).into()));
        if !mono {
            v.push((tr!("Farbe Chrom"), level_name(r.chrome).into()));
            v.push((tr!("Farbe Chrom FX Blau"), level_name(r.fx_blue).into()));
        }
        if r.smooth_skin != 0 {
            v.push((tr!("Haut glätten"), level_name(r.smooth_skin).into()));
        }
        v.push((tr!("Weißabgleich"), if r.wb == WB_KELVIN { format!("{} K", r.kelvin) } else { wb_name(r.wb) }));
        v.push((tr!("WB-Verschiebung"), format!("R {:+}, B {:+}", r.wb_red, r.wb_blue)));
        if r.dr_priority == 0 {
            v.push((tr!("Lichter"), dial(r.highlight)));
            v.push((tr!("Schatten (Tonwert)"), dial(r.shadow)));
        }
        if mono {
            v.push((tr!("Monochrome Farbe"), format!("WC {}, MG {}", dial(r.mono_wc), dial(r.mono_mg))));
        } else {
            v.push((tr!("Farbe (Sättigung)"), dial(r.color)));
        }
        v.push((tr!("Schärfe"), dial(r.sharpness)));
        v.push((tr!("Rauschreduzierung"), dial(i16::from(r.noise) * 10)));
        v.push((tr!("Klarheit"), dial(r.clarity)));
        v
    }

    /// Unterschiede zu `other` als (Bezeichnung, eigener Wert, anderer Wert).
    pub fn diff(&self, other: &Recipe) -> Vec<(&'static str, String, String)> {
        let (a, b) = (self.rows(), other.rows());
        let get = |rows: &[(&'static str, String)], k: &str| rows.iter().find(|(n, _)| *n == k).map_or_else(|| "–".to_string(), |(_, v)| v.clone());
        let mut keys: Vec<&'static str> = a.iter().map(|r| r.0).collect();
        keys.extend(b.iter().map(|r| r.0).filter(|k| !a.iter().any(|x| x.0 == *k)));
        keys.into_iter().map(|k| (k, get(&a, k), get(&b, k))).filter(|(_, x, y)| x != y).collect()
    }
}

/// Liest das Rezept aus dem EXIF einer Fuji-Aufnahme.
pub fn from_exif(exif: &exif::Exif) -> Option<Recipe> {
    match &exif.get_field(exif::Tag::MakerNote, exif::In::PRIMARY)?.value {
        exif::Value::Undefined(note, _) => from_makernote(note),
        _ => None,
    }
}

/// Liest das Rezept einer Datei (`None`: keine Fuji-Aufnahme).
pub fn read(path: &Path) -> Option<Recipe> {
    from_exif(&crate::meta::open_exif(path)?)
}

/// Liest das Rezept aus der Fuji-MakerNote (Tags wie in exiftool, FujiFilm-Tabelle).
pub fn from_makernote(note: &[u8]) -> Option<Recipe> {
    if note.get(..8)? != b"FUJIFILM" {
        return None;
    }
    let u16_at = |o: usize| Some(u16::from_le_bytes(note.get(o..o.checked_add(2)?)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(note.get(o..o.checked_add(4)?)?.try_into().ok()?));
    let ifd = u32_at(8)? as usize;
    let count = usize::from(u16_at(ifd)?).min(512);
    // Wert `k` eines Tags als Zahl mit Vorzeichen (die Typen unterscheiden sich je Kamera)
    let get = |tag: u16, k: usize| -> Option<i32> {
        let e = (0..count).map(|i| ifd + 2 + i * 12).find(|e| u16_at(*e) == Some(tag))?;
        let n = u32_at(e + 4)? as usize;
        if k >= n {
            return None;
        }
        let typ = u16_at(e + 2)?;
        let size = match typ {
            1 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 => 4,
            _ => return None,
        };
        let base = if n.checked_mul(size)? <= 4 { e + 8 } else { u32_at(e + 8)? as usize };
        let o = base.checked_add(k * size)?;
        Some(match typ {
            1 | 7 => i32::from(*note.get(o)?),
            6 => i32::from(*note.get(o)? as i8),
            3 => i32::from(u16_at(o)?),
            8 => i32::from(u16_at(o)? as i16),
            _ => u32_at(o)? as i32,
        })
    };
    // Schwarzweiß steht im Tag für die Sättigung, nicht bei der Filmsimulation
    let saturation = get(0x1003, 0);
    let film = match saturation {
        Some(0x300) => 0x06,
        Some(0x301) => 0x08,
        Some(0x302) => 0x07,
        Some(0x303) => 0x09,
        Some(0x310) => 0x0A,
        Some(0x500) => 0x0C,
        Some(0x501) => 0x0E,
        Some(0x502) => 0x0D,
        Some(0x503) => 0x0F,
        _ => match get(0x1401, 0)? {
            0x000 => 0x01,
            0x120 => 0x03,
            0x200 | 0x400 => 0x02,
            0x500 => 0x05,
            0x501 => 0x04,
            0x600 => 0x0B,
            0x700 => 0x10,
            0x800 => 0x11,
            0x900 => 0x12,
            0xA00 => 0x13,
            0xB00 => 0x14,
            0xC00 => FILM_FORTE_CHROME,
            _ => return None,
        },
    };
    let level = |tag| match get(tag, 0) {
        Some(32) => 1,
        Some(64) => 2,
        _ => 0,
    };
    let large = get(0x104C, 0) == Some(32);
    let grain = match (get(0x1047, 0), large) {
        (Some(16 | 32), false) => 2,
        (Some(48 | 64), false) => 3,
        (Some(16 | 32), true) => 4,
        (Some(48 | 64), true) => 5,
        _ => 1,
    };
    let wb = match get(0x1002, 0) {
        Some(0x1) => 0x8020,
        Some(0x2) => 0x8021,
        Some(0x100) => 0x0004,
        Some(0x200) => 0x8006,
        Some(0x300) => 0x8001,
        Some(0x301) => 0x8002,
        Some(0x302..=0x304) => 0x8003,
        Some(0x400) => 0x0006,
        Some(0x600) => 0x0008,
        Some(0xF00) => 0x8008,
        Some(0xF01) => 0x8009,
        Some(0xF02) => 0x800A,
        Some(0xFF0) => WB_KELVIN,
        None | Some(0) => 0x0002,
        Some(other) => other as u16,
    };
    // Verschiebung: neuere Kameras in Zwanzigsteln
    let shift = |k| get(0x100A, k).map_or(0, |v| if v % 20 == 0 { v / 20 } else { v }.clamp(-9, 9) as i8);
    let tone = |tag| get(tag, 0).map_or(0, |v| (-v * 10 / 16).clamp(-100, 100) as i16);
    let dr_priority = match get(0x1443, 0) {
        Some(0) => 3,
        Some(1) if get(0x1445, 0) == Some(2) => 2,
        Some(1) => 1,
        // Die X-T6 hat 0x1443 nicht mehr: Dort fehlt der Dynamikbereich, und 0x1457 ist gesetzt
        None if get(0x1402, 0).is_none() && get(0x1457, 0).is_some_and(|v| v != 0) => DR_PRIORITY_ON,
        _ => 0,
    };
    // 0x1402 = 1: von Hand eingestellt, Wert in 0x1403; 0 = Automatik
    let dr = match get(0x1402, 0) {
        Some(0) => 0,
        _ => get(0x1403, 0).filter(|v| matches!(v, 100 | 200 | 400 | 800)).unwrap_or(100) as u16,
    };
    Some(
        Recipe {
            film,
            grain,
            chrome: level(0x1048),
            fx_blue: level(0x104E),
            smooth_skin: level(0x104A),
            wb,
            kelvin: get(0x1005, 0).unwrap_or(0).clamp(0, 65535) as u16,
            wb_red: shift(0),
            wb_blue: shift(1),
            dr,
            dr_priority,
            highlight: tone(0x1041),
            shadow: tone(0x1040),
            color: 10
                * match saturation {
                    Some(0x80) => 1,
                    Some(0x100) => 2,
                    Some(0xC0) => 3,
                    Some(0xE0) => 4,
                    Some(0x180) => -1,
                    Some(0x200 | 0x400) => -2,
                    Some(0x4C0) => -3,
                    Some(0x4E0) => -4,
                    _ => 0,
                },
            sharpness: 10
                * match get(0x1001, 0) {
                    Some(0) => -4,
                    Some(1) => -3,
                    Some(2) => -2,
                    Some(0x82) => -1,
                    Some(0x84) => 1,
                    Some(4) => 2,
                    Some(5) => 3,
                    Some(6) => 4,
                    _ => 0,
                },
            clarity: (get(0x100F, 0).unwrap_or(0) / 100).clamp(-50, 50) as i16,
            noise: match get(0x100E, 0) {
                Some(0x100) => 2,
                Some(0x180) => 1,
                Some(0x1C0) => 3,
                Some(0x1E0) => 4,
                Some(0x200) => -2,
                Some(0x280) => -1,
                Some(0x2C0) => -3,
                Some(0x2E0) => -4,
                _ => 0,
            },
            mono_wc: get(0x1049, 0).map_or(0, |v| i16::from(v as u8 as i8) * 10),
            mono_mg: get(0x104B, 0).map_or(0, |v| i16::from(v as u8 as i8) * 10),
        }
        .normalized(),
    )
}

// ---------------------------------------------------------------------------
// Sammlung
// ---------------------------------------------------------------------------

/// Ein benanntes Profil der Sammlung.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub recipe: Recipe,
    /// Speicherplatz, aus dem es gelesen wurde („X-T5 C1“)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub slot: String,
    /// Freier Text: Quelle, empfohlene ISO und Belichtungskorrektur …
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Sammlung aller Profile (`looks.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Collection {
    pub profiles: Vec<Profile>,
}

/// Ergebnis von [`Collection::best_match`].
#[derive(Debug, Clone, PartialEq)]
pub struct Match<'a> {
    pub profile: &'a Profile,
    /// Abweichungen der Aufnahme vom Profil (leer = genau dieses Profil)
    pub diff: Vec<(&'static str, String, String)>,
}

/// Datei der Sammlung (neben der Konfiguration: Nutzerdaten, kein Zwischenspeicher).
pub fn collection_path() -> PathBuf {
    crate::paths::app_dir().join("looks.json")
}

impl Collection {
    /// Lädt die Sammlung; fehlt die Datei, ist sie leer. Eine beschädigte Datei ist ein Fehler,
    /// damit sie nie von einer leeren überschrieben wird.
    pub fn load_from(path: &Path) -> Result<Collection> {
        match std::fs::read_to_string(path) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} ist beschädigt", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Collection::default()),
            Err(e) => Err(e).with_context(|| format!("{} lesen", path.display())),
        }
    }

    pub fn load() -> Result<Collection> {
        Self::load_from(&collection_path())
    }

    /// Liest, ändert und speichert die Sammlung. fotoLib und fujiSims können zugleich offen
    /// sein, deshalb unter einer Sperre und immer auf dem Stand der Datei.
    pub fn update(change: impl FnOnce(&mut Collection)) -> Result<Collection> {
        let mut tries = 0;
        let _lock = loop {
            if let Some(l) = crate::os::try_lock_file("looks.lock") {
                break l;
            }
            tries += 1;
            if tries > 40 {
                bail!("looks.json ist gerade gesperrt");
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        Self::update_at(&collection_path(), change)
    }

    fn update_at(path: &Path, change: impl FnOnce(&mut Collection)) -> Result<Collection> {
        let mut c = Self::load_from(path)?;
        change(&mut c);
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&c)?).with_context(|| format!("{} schreiben", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("{} schreiben", path.display()))?;
        Ok(c)
    }

    /// Profil mit demselben Look. Was zum Look gehört, legt diese Funktion fest (für SQL ebenso
    /// [`Collection::names`]): alle Felder von [`Recipe`] **außer** der Priorität
    /// Dynamikbereich und der Klarheit. Beide gelten eher der einzelnen Aufnahme: Klarheit
    /// schaltet man oft vorübergehend aus, weil die Kamera damit lange rechnet. War die Priorität
    /// an, sind Dynamikbereich, Lichter und Schatten im Foto unbekannt und zählen nicht mit.
    /// Genau gleiche Einstellungen gehen vor; passen sonst verschieden benannte Profile, bleibt
    /// es offen (`None`). Autofokus, Belichtung, Bildgröße
    /// und Ähnliches werden gar nicht erst gelesen.
    pub fn find_look(&self, recipe: &Recipe) -> Option<&Profile> {
        let key = recipe.key();
        if let Some(p) = self.profiles.iter().find(|p| p.recipe.key() == key) {
            return Some(p);
        }
        let same = |p: &&Profile| {
            if recipe.tones_known() {
                p.recipe.tones_known() && p.recipe.key_with(0, 0) == recipe.key_with(0, 0)
            } else {
                p.recipe.key_with(DR_PRIORITY_ON, 0) == recipe.key_with(DR_PRIORITY_ON, 0)
            }
        };
        let mut hits = self.profiles.iter().filter(same);
        let first = hits.next()?;
        hits.all(|p| p.name.trim() == first.name.trim()).then_some(first)
    }

    /// Schlüssel → Name für alle Looks, die Fotos dieser Sammlung haben können (Regeln wie
    /// [`Collection::find_look`]). Bei gleichen Einstellungen gilt das erste Profil.
    pub fn names(&self) -> BTreeMap<String, String> {
        let named = || self.profiles.iter().map(|p| (p.name.trim(), &p.recipe)).filter(|p| !p.0.is_empty());
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        for (name, r) in named() {
            out.entry(r.key()).or_insert_with(|| name.to_string());
        }
        // Dieselben Looks mit anderer Priorität und Klarheit (−5 … +5); bei verschiedenen Namen
        // bleibt es offen
        let mut more: BTreeMap<String, Option<&str>> = BTreeMap::new();
        for (name, r) in named() {
            for prio in (0..=DR_PRIORITY_ON).filter(|p| *p != 0 || r.tones_known()) {
                for clarity in (-50..=50).step_by(10) {
                    more.entry(r.key_with(prio, clarity)).and_modify(|n| *n = n.filter(|n| *n == name)).or_insert(Some(name));
                }
            }
        }
        for (key, name) in more {
            if let Some(name) = name {
                out.entry(key).or_insert_with(|| name.to_string());
            }
        }
        out
    }

    /// Gibt dem Look einen Namen (vorhandenes Profil mit demselben Look umbenennen, sonst neu
    /// anlegen).
    pub fn name_look(&mut self, recipe: &Recipe, name: &str) {
        let known = self.find_look(recipe).map(|k| k.recipe.key());
        match self.profiles.iter_mut().find(|p| Some(p.recipe.key()) == known) {
            Some(p) => p.name = name.trim().to_string(),
            None => self.profiles.push(Profile { name: name.trim().to_string(), recipe: recipe.normalized(), ..Profile::default() }),
        }
    }

    /// Passendes Profil: derselbe Look ([`Collection::find_look`]), sonst das ähnlichste mit
    /// gleicher Filmsimulation und höchstens drei Abweichungen (beim Fotografieren verstellt).
    /// Klarheit, Priorität Dynamikbereich und die von ihr ersetzten Werte zählen dabei nicht –
    /// außer sie sind der einzige Grund, warum der Look offen bleibt.
    pub fn best_match(&self, recipe: &Recipe) -> Option<Match<'_>> {
        if let Some(profile) = self.find_look(recipe).filter(|p| !p.name.trim().is_empty()) {
            return Some(Match { profile, diff: Vec::new() });
        }
        self.profiles
            .iter()
            .filter(|p| !p.name.trim().is_empty() && p.recipe.film == recipe.film)
            .map(|p| {
                let mut diff = recipe.diff(&p.recipe);
                if recipe.dr_priority != p.recipe.dr_priority {
                    let replaced = [tr!("Dynamikbereich"), tr!("Lichter"), tr!("Schatten (Tonwert)")];
                    diff.retain(|d| !replaced.contains(&d.0));
                }
                let ignored = [tr!("Priorität Dynamikbereich"), tr!("Klarheit")];
                if diff.iter().any(|d| !ignored.contains(&d.0)) {
                    diff.retain(|d| !ignored.contains(&d.0));
                }
                Match { profile: p, diff }
            })
            .filter(|m| m.diff.len() <= 3)
            .min_by_key(|m| m.diff.len())
    }
}

/// Legt die Namenstabelle an (Spiegel der Sammlung für SQL).
pub fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS look_names (look TEXT PRIMARY KEY, name TEXT NOT NULL);")?;
    crate::look_keywords::ensure_table(conn)
}

/// Überträgt die Namen der Sammlung in die Datenbank (für Filter und Stichwörter), siehe
/// [`Collection::names`].
pub fn sync_names(conn: &Connection, c: &Collection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    // Schlüssel mit dem vorläufigen Forte-Chrome-Wert umschreiben (spart erneutes Auslesen)
    tx.execute(
        "UPDATE exif_values SET look = replace(look, ?1, ?2) WHERE look LIKE ?1 || '%'",
        [format!("1:{OLD_FORTE_CHROME},"), format!("1:{FILM_FORTE_CHROME},")],
    )?;
    tx.execute("DELETE FROM look_names", [])?;
    for (look, name) in c.names() {
        tx.execute("INSERT INTO look_names (look, name) VALUES (?1, ?2)", [look, name])?;
    }
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Rezepttext
// ---------------------------------------------------------------------------

/// Aus kopiertem Text gelesenes Rezept.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub recipe: Recipe,
    /// Gefundene Angaben (Bezeichnungen aus dem Text)
    pub found: usize,
    /// ISO und Belichtungskorrektur: gehören nicht zum Profil, nur als Notiz
    pub note: String,
}

/// Liest ein Rezept aus kopiertem Text (Webseite mit „Highlight Tone -1“, „White Balance:
/// Daylight, +2 Red & -3 Blue“ …). Bezeichnung und Wert dürfen in einer oder zwei Zeilen
/// stehen. `None`, wenn keine Filmsimulation oder zu wenige Angaben vorkommen.
pub fn parse_text(text: &str) -> Option<Parsed> {
    // Reihenfolge: längere Bezeichnungen vor kürzeren („Color Chrome FX Blue“ vor „Color“)
    const LABELS: &[(&str, &str)] = &[
        ("film simulation", "film"),
        ("d-range priority", "drp"),
        ("d range priority", "drp"),
        ("dynamic range priority", "drp"),
        ("dynamic range", "dr"),
        ("grain effect", "grain"),
        ("grain", "grain"),
        ("color chrome fx blue", "fxb"),
        ("colour chrome fx blue", "fxb"),
        ("color chrome effect", "cc"),
        ("colour chrome effect", "cc"),
        ("color chrome", "cc"),
        ("colour chrome", "cc"),
        ("smooth skin effect", "skin"),
        ("white balance shift", "shift"),
        ("wb shift", "shift"),
        ("white balance", "wb"),
        ("highlight tone", "h"),
        ("highlights", "h"),
        ("highlight", "h"),
        ("shadow tone", "s"),
        ("shadows", "s"),
        ("shadow", "s"),
        ("saturation", "col"),
        ("color", "col"),
        ("colour", "col"),
        ("sharpness", "sh"),
        ("sharpening", "sh"),
        ("high iso nr", "nr"),
        ("high iso noise reduction", "nr"),
        ("noise reduction", "nr"),
        ("clarity", "cl"),
        ("exposure compensation", "ev"),
        ("exposure comp", "ev"),
        ("iso", "iso"),
    ];
    let text = text.replace(['−', '–', '‒'], "-").replace('½', ".5").replace(['\u{a0}', '\t', '*'], " ");
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let label = |l: &str| -> Option<(&'static str, String)> {
        let low = l.to_lowercase();
        let (name, key) = LABELS.iter().find(|(n, _)| {
            low.strip_prefix(n).is_some_and(|r| r.is_empty() || r.starts_with([':', ' ', '-', '+']))
        })?;
        // `name` ist ASCII, also gilt die Länge auch im Original
        Some((key, l[name.len()..].trim_start_matches([':', ' ']).trim().to_string()))
    };
    let mut r = Recipe::default();
    let (mut found, mut film) = (0, false);
    let mut note = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((key, mut value)) = label(lines[i]) else {
            i += 1;
            continue;
        };
        i += 1;
        if value.is_empty() {
            // Wert steht in der nächsten Zeile
            match lines.get(i) {
                Some(l) if label(l).is_none() => {
                    value = l.trim_start_matches([':', ' ']).to_string();
                    i += 1;
                }
                _ => continue,
            }
        }
        // Fließtext („Color is …“) und Wiederholungen übergehen: der erste Treffer zählt
        if seen.contains(&key) || value.chars().count() > 80 {
            continue;
        }
        let low = value.to_lowercase();
        let ok = match key {
            "film" => parse_film(&low).map(|f| {
                r.film = f;
                film = true;
            }),
            "drp" => match () {
                _ if low.contains("weak") => Some(1),
                _ if low.contains("strong") => Some(2),
                _ if low.contains("auto") => Some(3),
                _ if low.contains("off") => Some(0),
                _ => None,
            }
            .map(|p| r.dr_priority = p),
            "dr" => if low.contains("auto") { Some(0) } else { numbers(&low).first().map(|n| n.abs() as u16).filter(|n| [100, 200, 400].contains(n)) }.map(|d| r.dr = d),
            "grain" => parse_level(&low).map(|l| {
                r.grain = match (l, low.contains("large")) {
                    (0, _) => 1,
                    (1, false) => 2,
                    (2, false) => 3,
                    (1, true) => 4,
                    _ => 5,
                }
            }),
            "cc" => parse_level(&low).map(|l| r.chrome = l),
            "fxb" => parse_level(&low).map(|l| r.fx_blue = l),
            "skin" => parse_level(&low).map(|l| r.smooth_skin = l),
            "wb" => parse_wb(&low).map(|(wb, k)| {
                (r.wb, r.kelvin) = (wb, k);
                if let Some((a, b)) = parse_shift(&low) {
                    (r.wb_red, r.wb_blue) = (a, b);
                }
            }),
            "shift" => parse_shift(&low).map(|(a, b)| (r.wb_red, r.wb_blue) = (a, b)),
            "h" => parse_dial(&low, 40).map(|v| r.highlight = v),
            "s" => parse_dial(&low, 40).map(|v| r.shadow = v),
            "col" => parse_dial(&low, 40).map(|v| r.color = v),
            "sh" => parse_dial(&low, 40).map(|v| r.sharpness = v),
            "cl" => parse_dial(&low, 50).map(|v| r.clarity = v),
            "nr" => parse_dial(&low, 40).map(|v| r.noise = (v / 10) as i8),
            "iso" => low.contains(|c: char| c.is_ascii_digit()).then(|| note.push(format!("ISO: {value}"))),
            _ => low.contains(|c: char| c.is_ascii_digit()).then(|| note.push(format!("{}: {value}", tr!("Belichtungskorrektur")))),
        };
        if ok.is_some() {
            seen.push(key);
            found += usize::from(!matches!(key, "iso" | "ev"));
        }
    }
    (film && found >= 4).then(|| Parsed { recipe: r.normalized(), found, note: note.join("\n") })
}

/// Zahlen im Text („+2/3 to +1“ → 2, 3, 1); Vorzeichen nur direkt vor der Ziffer.
fn numbers(s: &str) -> Vec<f64> {
    let s = s.replace(',', " ");
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if let Ok(v) = s[start..i].trim_end_matches('.').parse::<f64>() {
                out.push(if start > 0 && b[start - 1] == b'-' { -v } else { v });
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Regler in Zehnteln; außerhalb ±`max` ist es kein Reglerwert.
fn parse_dial(s: &str, max: i16) -> Option<i16> {
    let v = numbers(s).first().map(|n| (n * 10.0).round() as i32)?;
    (v.abs() <= i32::from(max)).then_some(v as i16)
}

fn parse_level(s: &str) -> Option<u8> {
    match () {
        _ if s.contains("strong") => Some(2),
        _ if s.contains("weak") => Some(1),
        _ if s.contains("off") || s.contains("none") => Some(0),
        _ => None,
    }
}

fn parse_film(s: &str) -> Option<u16> {
    let c: String = s.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    // Filter bei Schwarzweiß: „Acros+Ye“, „Acros (R filter)“, „Monochrome + Red“
    let filter = |base: &str, plain: u16| {
        let rest = c.split_once(base).map(|(_, r)| r).unwrap_or("").trim_start_matches("filter");
        match rest.chars().next() {
            Some('y') => plain + 1,
            Some('r') => plain + 2,
            Some('g') => plain + 3,
            _ => plain,
        }
    };
    Some(match () {
        _ if c.contains("acros") => filter("acros", 0x0C),
        _ if c.contains("monochrome") => filter("monochrome", 0x06),
        _ if c.contains("sepia") => 0x0A,
        _ if c.contains("classicchrome") => 0x0B,
        _ if c.contains("fortechrome") => FILM_FORTE_CHROME,
        _ if c.contains("classicneg") => 0x11,
        _ if c.contains("nostalgicneg") => 0x13,
        _ if c.contains("bleach") => 0x12,
        _ if c.contains("eterna") => 0x10,
        _ if c.contains("reala") => 0x14,
        _ if c.contains("proneg") && c.contains("std") => 0x05,
        _ if c.contains("proneg") && c.contains("hi") => 0x04,
        _ if c.contains("astia") => 0x03,
        _ if c.contains("velvia") => 0x02,
        _ if c.contains("provia") => 0x01,
        _ => return None,
    })
}

fn parse_wb(s: &str) -> Option<(u16, u16)> {
    let kelvin = numbers(s).into_iter().find(|n| (2500.0..=10000.0).contains(n));
    Some(match () {
        _ if kelvin.is_some() => (WB_KELVIN, kelvin? as u16),
        _ if s.contains("ambience") || s.contains("ambiance") => (0x8021, 0),
        _ if s.contains("auto") && s.contains("white") => (0x8020, 0),
        _ if s.contains("auto") || s.starts_with("awb") => (0x0002, 0),
        _ if s.contains("daylight") || s.contains("sunny") || s.contains("fine") => (0x0004, 0),
        _ if s.contains("shade") || s.contains("cloudy") => (0x8006, 0),
        _ if s.contains("fluorescent") && s.contains('3') => (0x8003, 0),
        _ if s.contains("fluorescent") && s.contains('2') => (0x8002, 0),
        _ if s.contains("fluorescent") => (0x8001, 0),
        _ if s.contains("incandescent") || s.contains("tungsten") => (0x0006, 0),
        _ if s.contains("underwater") => (0x0008, 0),
        _ => return None,
    })
}

/// „R +2 / B -3“, „+2 Red & -3 Blue“, „R:2 B:-3“.
fn parse_shift(s: &str) -> Option<(i8, i8)> {
    let re = regex::Regex::new(r"(?:\b(?:r|red)\b\s*:?\s*([+-]?\s*\d))|(?:([+-]?\s*\d)\s*(?:r|red)\b)").ok()?;
    let rb = regex::Regex::new(r"(?:\b(?:b|blue)\b\s*:?\s*([+-]?\s*\d))|(?:([+-]?\s*\d)\s*(?:b|blue)\b)").ok()?;
    let val = |re: &regex::Regex| -> Option<i8> {
        let c = re.captures(s)?;
        c.get(1).or(c.get(2))?.as_str().replace([' ', '+'], "").parse().ok()
    };
    // „+2 red -3 blue“: Zahl vor der Farbe hat Vorrang vor der danach
    let before = regex::Regex::new(r"([+-]?\d)\s*(?:r|red)\b.*?([+-]?\d)\s*(?:b|blue)\b").ok()?;
    if let Some(c) = before.captures(s) {
        return Some((c[1].replace('+', "").parse().ok()?, c[2].replace('+', "").parse().ok()?));
    }
    Some((val(&re)?, val(&rb)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(tags: &[(u16, u16, &[i32])]) -> Vec<u8> {
        let mut v = b"FUJIFILM\x0c\0\0\0".to_vec();
        v.extend((tags.len() as u16).to_le_bytes());
        let mut extra = Vec::new();
        let data = 14 + tags.len() * 12;
        for (t, ty, vals) in tags {
            let bytes: Vec<u8> = vals
                .iter()
                .flat_map(|x| match ty {
                    1 | 6 => vec![*x as u8],
                    3 => (*x as u16).to_le_bytes().to_vec(),
                    _ => x.to_le_bytes().to_vec(),
                })
                .collect();
            v.extend(t.to_le_bytes());
            v.extend(ty.to_le_bytes());
            v.extend((vals.len() as u32).to_le_bytes());
            if bytes.len() <= 4 {
                let mut b = bytes;
                b.resize(4, 0);
                v.extend(b);
            } else {
                v.extend(((data + extra.len()) as u32).to_le_bytes());
                extra.extend(bytes);
            }
        }
        v.extend(extra);
        v
    }

    #[test]
    fn makernote_color_and_mono() {
        let n = note(&[
            (0x1001, 3, &[0x82]),
            (0x1002, 3, &[0x100]),
            (0x1003, 3, &[0x100]),
            (0x1005, 3, &[5500]),
            (0x100A, 9, &[40, -80]),
            (0x100E, 3, &[0x2E0]),
            (0x100F, 9, &[-2000]),
            (0x1040, 9, &[32]),
            (0x1041, 9, &[-8]),
            (0x1047, 9, &[32]),
            (0x1048, 9, &[64]),
            (0x104C, 3, &[16]),
            (0x104E, 9, &[32]),
            (0x1401, 3, &[0x600]),
            (0x1402, 3, &[1]),
            (0x1403, 3, &[400]),
        ]);
        let r = from_makernote(&n).unwrap();
        let want = Recipe {
            film: 0x0B,
            grain: 2,
            chrome: 2,
            fx_blue: 1,
            wb: 4,
            wb_red: 2,
            wb_blue: -4,
            dr: 400,
            highlight: 5,
            shadow: -20,
            color: 20,
            sharpness: -10,
            clarity: -20,
            noise: -4,
            ..Recipe::default()
        };
        assert_eq!(r, want, "Kelvin zählt nur beim Kelvin-Abgleich");
        assert_eq!(r.short(), "Classic Chrome · DR400 · Grain Weak Small · CC Strong · FXB Weak · WB Daylight R+2 B-4 · H+0.5 · S-2 · Col+2 · Sh-1 · NR-4 · Cl-2");
        // Acros mit Rotfilter steht bei der Sättigung; Farbregler gibt es dort nicht
        let m = from_makernote(&note(&[(0x1003, 3, &[0x501]), (0x1048, 9, &[64]), (0x1049, 6, &[-18]), (0x1443, 3, &[1]), (0x1445, 3, &[2])])).unwrap();
        assert_eq!((m.film, m.chrome, m.mono_wc, m.dr_priority), (0x0E, 0, -180, 2));
        // X-T6 mit Priorität Dynamikbereich: kein Dynamikbereich, dafür 0x1457
        let x = from_makernote(&note(&[(0x1401, 3, &[0xC00]), (0x1457, 3, &[0x60])])).unwrap();
        assert_eq!((x.film, x.dr_priority, x.dr), (FILM_FORTE_CHROME, DR_PRIORITY_ON, 0));
        assert_eq!(x.short(), "Forte Chrome · DR-P On");
        assert_eq!(Recipe::from_key(&x.key()), Some(x.clone()));
        let off = from_makernote(&note(&[(0x1401, 3, &[0xC00]), (0x1402, 3, &[1]), (0x1403, 3, &[400]), (0x1457, 3, &[0])])).unwrap();
        assert_eq!((off.dr_priority, off.dr), (0, 400));
        // Die Priorität gehört nicht zum Look: gleiches Profil
        let mut c = Collection::default();
        c.name_look(&Recipe { highlight: -20, shadow: 20, ..off }, "Sommer");
        let m = c.best_match(&x).unwrap();
        assert_eq!((m.profile.name.as_str(), m.diff.len()), ("Sommer", 0));
        assert!(from_makernote(b"Nikon\0\x02\x10\0\0MM\0*").is_none());
        assert!(from_makernote(&n[..60]).is_none(), "abgeschnitten: kein falscher Look");
    }

    #[test]
    fn matching_and_names() {
        let base = Recipe { film: 0x11, wb_red: 2, ..Recipe::default() };
        let mut c = Collection::default();
        c.name_look(&base, " Herbst ");
        c.name_look(&Recipe { film: 0x02, ..Recipe::default() }, "Kräftig");
        assert_eq!(c.profiles.len(), 2);
        assert!(c.best_match(&base).unwrap().diff.is_empty());
        let near = Recipe { shadow: 10, ..base.clone() };
        let m = c.best_match(&near).unwrap();
        assert_eq!((m.profile.name.as_str(), m.diff.len()), ("Herbst", 1));
        assert_eq!((m.diff[0].1.as_str(), m.diff[0].2.as_str()), ("+1", "0"));
        let far = Recipe { shadow: 10, highlight: 10, color: 20, sharpness: 10, ..base.clone() };
        assert!(c.best_match(&far).is_none());
        c.name_look(&base, "Winter");
        assert_eq!((c.profiles.len(), c.profiles[0].name.as_str()), (2, "Winter"));
    }

    #[test]
    fn collection_file_is_never_overwritten_when_broken() {
        let p = std::env::temp_dir().join(format!("fotocore-looks-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        Collection::update_at(&p, |c| c.name_look(&Recipe::default(), "Standard")).unwrap();
        assert_eq!(Collection::load_from(&p).unwrap().profiles[0].name, "Standard");
        std::fs::write(&p, "{ kaputt").unwrap();
        assert!(Collection::update_at(&p, |c| c.profiles.clear()).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ kaputt");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn recipe_text_from_web_pages() {
        // Bezeichnung und Wert in getrennten Zeilen, davor und danach Fließtext
        let a = "Beispielrezept\nby otto\nColor of autumn, warm and soft.\nFilm Simulation\nClassic Neg\nDynamic Range\nDR400%\nGrain Effect\nStrong / Large\nColor Chrome\nStrong\nColor Chrome FX Blue\nWeak\nWhite Balance\nDaylight\nWB Shift\nR +2 / B -3\nHighlight Tone\n-1\nShadow Tone\n-2\nColor\n+2\nSharpness\n-2\nClarity\n-2\nHigh ISO NR\n-4\nExposure Comp\n+2/3 to +1 1/3\nISO\nAuto, 640 to 3200\n";
        let p = parse_text(a).unwrap();
        let want = Recipe {
            film: 0x11,
            grain: 5,
            chrome: 2,
            fx_blue: 1,
            wb: 4,
            wb_red: 2,
            wb_blue: -3,
            dr: 400,
            highlight: -10,
            shadow: -20,
            color: 20,
            sharpness: -20,
            clarity: -20,
            noise: -4,
            ..Recipe::default()
        };
        assert_eq!(p.recipe, want);
        assert!(p.note.contains("ISO: Auto, 640 to 3200") && p.note.contains("+2/3 to +1 1/3"));
        // alles in einer Zeile, andere Schreibweise
        let b = "Film Simulation: Acros (Acros+Ye, Acros+R, or Acros+G)\nDynamic Range: DR200\nGrain Effect: Weak, Small\nWhite Balance: 6500K, +2 Red & -4 Blue\nHighlight: -0.5\nShadow: +1.5\nNoise Reduction: −4\n";
        let p = parse_text(b).unwrap().recipe;
        assert_eq!((p.wb, p.kelvin, p.wb_red, p.wb_blue), (WB_KELVIN, 6500, 2, -4));
        assert_eq!((p.highlight, p.shadow, p.noise, p.grain, p.dr), (-5, 15, -4, 2, 200));
        assert!(parse_text("Color\nSharpness\nNur ein Text über Velvia").is_none());
    }

    #[test]
    fn film_spellings() {
        for (s, want) in [
            ("acros+ye filter", 0x0D),
            ("acros + r", 0x0E),
            ("monochrome+g", 0x09),
            ("monochrome", 0x06),
            ("pro neg. std", 0x05),
            ("pro neg hi", 0x04),
            ("reala ace", 0x14),
            ("eterna bleach bypass", 0x12),
            ("classic negative", 0x11),
            ("provia/standard", 0x01),
        ] {
            assert_eq!(parse_film(s), Some(want), "{s}");
        }
    }

    /// Priorität Dynamikbereich und Klarheit unterscheiden keine Looks; `names` (SQL) und `find_look`
    /// entscheiden gleich.
    #[test]
    fn dr_priority_and_clarity_do_not_make_a_look() {
        let summer = Recipe { film: 0x13, color: 20, highlight: -10, dr: 400, ..Recipe::default() };
        let photo = |r: &Recipe, dr_priority| Recipe { dr_priority, ..r.clone() }.normalized();
        let mut c = Collection::default();
        c.name_look(&summer, "Sommer");
        let check = |c: &Collection, r: &Recipe, want: Option<&str>| {
            assert_eq!(c.find_look(r).map(|p| p.name.as_str()), want, "{}", r.short());
            assert_eq!(c.names().get(&r.key()).map(String::as_str), want, "{}", r.short());
        };
        for prio in 0..=DR_PRIORITY_ON {
            check(&c, &photo(&summer, prio), Some("Sommer"));
            assert!(c.best_match(&photo(&summer, prio)).unwrap().diff.is_empty());
        }
        // Anderes zählt weiter, auch der Dynamikbereich selbst; die Priorität zählt nicht mit
        check(&c, &Recipe { dr: 100, ..summer.clone() }, None);
        let grain = photo(&Recipe { grain: 3, ..summer.clone() }, DR_PRIORITY_ON);
        check(&c, &grain, None);
        assert_eq!(c.best_match(&grain).unwrap().diff.len(), 1);
        // Umbenennen über ein Foto mit Priorität trifft denselben Look
        c.name_look(&photo(&summer, DR_PRIORITY_ON), "Hochsommer");
        assert_eq!((c.profiles.len(), c.profiles[0].name.as_str(), &c.profiles[0].recipe), (1, "Hochsommer", &summer));
        // Zwei Looks, die sich nur in den ersetzten Werten unterscheiden: bleibt offen
        let soft = Recipe { shadow: -20, ..summer.clone() };
        c.name_look(&soft, "Weich");
        check(&c, &soft, Some("Weich"));
        check(&c, &photo(&summer, DR_PRIORITY_ON), None);
        assert!(!c.best_match(&photo(&summer, DR_PRIORITY_ON)).unwrap().diff.is_empty());
        // Klarheit unterscheidet nur, wenn sonst nichts entscheidet
        let mut c = Collection::default();
        let clear = Recipe { clarity: -50, ..summer.clone() };
        c.name_look(&clear, "Sommer");
        for r in [summer.clone(), Recipe { clarity: 30, ..summer.clone() }, photo(&summer, DR_PRIORITY_ON)] {
            check(&c, &r, Some("Sommer"));
        }
        assert_eq!(c.best_match(&Recipe { grain: 3, ..summer.clone() }).unwrap().diff.len(), 1);
        assert_eq!(c.profiles[0].recipe.clarity, -50, "bleibt gespeichert");
        c.profiles.push(Profile { name: "Klar".into(), recipe: Recipe { clarity: 20, ..summer.clone() }, ..Profile::default() });
        check(&c, &clear, Some("Sommer"));
        check(&c, &Recipe { clarity: 20, ..summer.clone() }, Some("Klar"));
        check(&c, &summer, None);
        assert_eq!(c.best_match(&summer).unwrap().diff.len(), 1);
        // Kameraprofil mit Priorität: Die verdeckten Werte sind bekannt und zählen
        let mut c = Collection { profiles: vec![Profile { name: "Reise".into(), recipe: Recipe { dr_priority: 3, ..summer.clone() }, ..Profile::default() }] };
        check(&c, &summer, Some("Reise"));
        check(&c, &photo(&summer, DR_PRIORITY_ON), Some("Reise"));
        // … ohne sie wird nicht geraten
        c.profiles[0].recipe = photo(&summer, 3);
        check(&c, &Recipe { dr: 0, highlight: 0, shadow: 0, ..summer.clone() }, None);
        check(&c, &photo(&summer, DR_PRIORITY_ON), Some("Reise"));
    }

    #[test]
    fn key_round_trip() {
        let r = Recipe { film: FILM_FORTE_CHROME, wb: WB_KELVIN, kelvin: 5600, wb_blue: -5, highlight: -15, noise: -4, ..Recipe::default() };
        assert_eq!(Recipe::from_key(&r.key()), Some(r.clone()));
        // vorläufiger Forte-Chrome-Wert aus älteren Ständen
        assert_eq!(Recipe::from_key(&r.key().replace("1:21,", "1:64512,")), Some(r.clone()));
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Recipe>(&json.replace("\"film\":21", "\"film\":64512")).unwrap(), r);
        assert_eq!(Recipe::from_key("1:1,2"), None);
        assert_eq!(Recipe::from_key("quatsch"), None);
    }
}
