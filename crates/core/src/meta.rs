//! Auslesen von Aufnahmedatum und Kameradaten aus JPEG, HEIF, Kamera-RAWs ([`crate::raw`])
//! und QuickTime/MP4-Videos.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

#[derive(Debug, Clone, Default)]
pub struct Meta {
    /// Aufnahmezeitpunkt (lokale Zeit der Kamera).
    pub taken: Option<NaiveDateTime>,
    /// Woher `taken` stammt ("EXIF", "Video", "Dateidatum").
    pub source: &'static str,
    pub make: String,
    pub model: String,
    pub lens: String,
    pub iso: String,
    pub serial: String,
    /// Aufnahmedaten als Zahlen für Filter (nur Bilder mit EXIF), siehe [`crate::exif_values`]
    pub shot: Option<crate::exif_values::Values>,
    /// Änderungsdatum der Datei (Platzhalter `{fdate}`).
    pub modified: Option<NaiveDateTime>,
    /// Name des Ordners, in dem die Datei liegt, z. B. `100_FUJI` (Platzhalter `{folder}`).
    pub folder: String,
}

/// Liest die Metadaten einer Datei. Fehlt das Aufnahmedatum, wird das
/// Änderungsdatum der Datei verwendet.
pub fn read(path: &Path, is_video: bool) -> Meta {
    let mut meta = if is_video {
        read_video(path).unwrap_or_default()
    } else {
        read_exif(path).unwrap_or_default()
    };
    meta.folder = path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    meta.modified = std::fs::metadata(path).and_then(|md| md.modified()).ok().map(|t| chrono::DateTime::<Local>::from(t).naive_local());
    if meta.taken.is_some() {
        meta.source = if is_video { "Video" } else { "EXIF" };
    } else if let Some(dt) = meta.modified {
        meta.taken = Some(dt);
        meta.source = "Dateidatum";
    }
    meta
}

/// EXIF-Block einer Datei. Kamera-RAWs (RAF, NEF, CR3, ORF, RW2 …) über [`crate::raw::exif`],
/// sonst JPEG/HEIF/PNG/WebP über den Container-Leser.
pub(crate) fn open_exif(path: &Path) -> Option<exif::Exif> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 16];
    file.read_exact(&mut head).ok()?;
    if crate::raw::is_raw_container(&head) {
        return crate::raw::exif(path);
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    exif::Reader::new().read_from_container(&mut BufReader::new(file)).ok()
}

/// Text eines EXIF-Felds (ASCII ohne Nullen, sonst die Standarddarstellung).
pub(crate) fn field_text(exif: &exif::Exif, tag: exif::Tag) -> String {
    exif.get_field(tag, exif::In::PRIMARY)
        .map(|f| match &f.value {
            exif::Value::Ascii(v) => v
                .iter()
                .map(|s| String::from_utf8_lossy(s).trim().trim_end_matches('\0').to_string())
                .collect::<Vec<_>>()
                .join(" "),
            _ => f.display_value().to_string(),
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn read_exif(path: &Path) -> Option<Meta> {
    let exif = open_exif(path)?;
    let text = |tag: exif::Tag| field_text(&exif, tag);
    let date = |tag: exif::Tag| -> Option<NaiveDateTime> {
        let f = exif.get_field(tag, exif::In::PRIMARY)?;
        if let exif::Value::Ascii(v) = &f.value {
            let dt = exif::DateTime::from_ascii(v.first()?).ok()?;
            NaiveDate::from_ymd_opt(dt.year as i32, dt.month as u32, dt.day as u32)?.and_hms_opt(
                dt.hour as u32,
                dt.minute as u32,
                dt.second as u32,
            )
        } else {
            None
        }
    };

    let taken = date(exif::Tag::DateTimeOriginal)
        .or_else(|| date(exif::Tag::DateTimeDigitized))
        .or_else(|| date(exif::Tag::DateTime));

    Some(Meta {
        taken,
        source: "",
        make: text(exif::Tag::Make),
        model: text(exif::Tag::Model),
        lens: text(exif::Tag::LensModel),
        iso: text(exif::Tag::PhotographicSensitivity),
        serial: text(exif::Tag::BodySerialNumber),
        shot: Some(crate::exif_values::from_exif(&exif)),
        ..Default::default()
    })
}

/// Aufnahmedaten für die Info-Anzeige, fertig formatiert (leer = nicht vorhanden).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shooting {
    pub camera: String,
    pub lens: String,
    /// z. B. „33 mm (50 mm KB)“
    pub focal: String,
    /// z. B. „f/1.4“
    pub aperture: String,
    /// z. B. „1/250 s“
    pub shutter: String,
    pub iso: String,
    /// z. B. „+0,7 EV“ (leer bei 0)
    pub exposure_comp: String,
    /// Belichtungsprogramm (Manuell, Zeitautomatik …)
    pub program: String,
    pub metering: String,
    pub flash: String,
    pub white_balance: String,
    /// Aufnahmezeitpunkt „TT.MM.JJJJ HH:MM:SS“
    pub taken: String,
    /// GPS-Position „48.20830, 16.37380“
    pub gps: String,
    /// Bildeinstellungen einer Fuji-Aufnahme
    pub look: Option<crate::fuji_look::Recipe>,
}

/// Liest Kamera-/Belichtungsdaten (JPEG, RAF, TIFF-RAWs, HEIF).
pub fn shooting(path: &Path) -> Option<Shooting> {
    let exif = open_exif(path)?;
    let text = |t| field_text(&exif, t);
    let rational = |t| -> Option<f64> {
        match &exif.get_field(t, exif::In::PRIMARY)?.value {
            exif::Value::Rational(v) => v.first().map(|r| r.to_f64()),
            exif::Value::SRational(v) => v.first().map(|r| r.to_f64()),
            _ => None,
        }
    };
    let uint = |t| exif.get_field(t, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0));

    let (make, model) = (text(exif::Tag::Make), text(exif::Tag::Model));
    let camera = camera_name(&make, &model);
    let lens_make = text(exif::Tag::LensMake);
    let mut lens = text(exif::Tag::LensModel);
    if !lens_make.is_empty() && !lens.is_empty() && !lens.to_lowercase().contains(&lens_make.to_lowercase()) {
        lens = format!("{lens_make} {lens}");
    }
    let focal = match (rational(exif::Tag::FocalLength), uint(exif::Tag::FocalLengthIn35mmFilm)) {
        (Some(f), Some(kb)) if kb > 0 && (kb as f64 - f).abs() >= 1.0 => crate::tr!("{f} mm ({kb} mm KB)", f = num(f, 1), kb),
        (Some(f), _) => format!("{} mm", num(f, 1)),
        (None, Some(kb)) if kb > 0 => crate::tr!("{kb} mm KB", kb),
        _ => String::new(),
    };
    let aperture = rational(exif::Tag::FNumber).filter(|f| *f > 0.0).map(|f| format!("f/{}", num(f, 1).replace(',', "."))).unwrap_or_default();
    let shutter = rational(exif::Tag::ExposureTime).filter(|t| *t > 0.0).map(shutter_text).unwrap_or_default();
    let iso = uint(exif::Tag::PhotographicSensitivity).map(|i| i.to_string()).unwrap_or_default();
    let exposure_comp = rational(exif::Tag::ExposureBiasValue)
        .filter(|e| e.abs() >= 0.05)
        .map(|e| format!("{}{} EV", if e > 0.0 { "+" } else { "−" }, num(e.abs(), 1)))
        .unwrap_or_default();
    // Nur Anzeige: gleich in der Oberflächensprache
    use crate::tr;
    let program = match uint(exif::Tag::ExposureProgram) {
        Some(1) => tr!("Manuell"),
        Some(2) => tr!("Programmautomatik"),
        Some(3) => tr!("Zeitautomatik (A)"),
        Some(4) => tr!("Blendenautomatik (S)"),
        Some(5) => tr!("Kreativprogramm"),
        Some(6) => tr!("Actionprogramm"),
        Some(7) => tr!("Porträt"),
        Some(8) => tr!("Landschaft"),
        _ => "",
    }
    .to_string();
    let metering = match uint(exif::Tag::MeteringMode) {
        Some(1) => tr!("Integral"),
        Some(2) => tr!("Mittenbetont"),
        Some(3) => tr!("Spot"),
        Some(4) => tr!("Mehrfeld-Spot"),
        Some(5) => tr!("Mehrfeld"),
        Some(6) => tr!("Teilmessung"),
        _ => "",
    }
    .to_string();
    let flash = match uint(exif::Tag::Flash) {
        Some(v) if v & 1 == 1 => tr!("ausgelöst"),
        Some(_) => tr!("nicht ausgelöst"),
        None => "",
    }
    .to_string();
    let white_balance = match uint(exif::Tag::WhiteBalance) {
        Some(0) => tr!("Automatisch"),
        Some(1) => tr!("Manuell"),
        _ => "",
    }
    .to_string();
    let taken = (|| {
        let f = exif.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)?;
        let exif::Value::Ascii(v) = &f.value else { return None };
        let d = exif::DateTime::from_ascii(v.first()?).ok()?;
        Some(if crate::i18n::lang() == crate::i18n::Lang::De {
            format!("{:02}.{:02}.{:04} {:02}:{:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute, d.second)
        } else {
            format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", d.year, d.month, d.day, d.hour, d.minute, d.second)
        })
    })()
    .unwrap_or_default();
    let coord = |val: exif::Tag, refr: exif::Tag| -> Option<f64> {
        let exif::Value::Rational(v) = &exif.get_field(val, exif::In::PRIMARY)?.value else { return None };
        if v.len() < 3 {
            return None;
        }
        let deg = v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0;
        let r = text(refr);
        Some(if r.starts_with('S') || r.starts_with('W') { -deg } else { deg })
    };
    let gps = match (coord(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef), coord(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef)) {
        (Some(la), Some(lo)) if la.is_finite() && lo.is_finite() && (la != 0.0 || lo != 0.0) => format!("{la:.5}, {lo:.5}"),
        _ => String::new(),
    };
    Some(Shooting { camera, lens, focal, aperture, shutter, iso, exposure_comp, program, metering, flash, white_balance, taken, gps, look: crate::fuji_look::from_exif(&exif) })
}

/// „FUJIFILM“ + „X-T5“ → „FUJIFILM X-T5“; doppelte Herstellernamen im Modell weglassen,
/// Firmenzusätze kürzen („OLYMPUS CORPORATION“ + „E-M1MarkII“ → „OLYMPUS E-M1MarkII“).
pub fn camera_name(make: &str, model: &str) -> String {
    let upper = make.to_uppercase();
    let make = if make.split_whitespace().count() > 1 && ["CORPORATION", "CORP.", "COMPANY", "CO.,", "LTD", "INC."].iter().any(|s| upper.contains(s)) {
        make.split_whitespace().next().unwrap_or(make).trim_end_matches(',')
    } else {
        make
    };
    let first = make.split_whitespace().next().unwrap_or("").to_lowercase();
    if model.is_empty() {
        make.to_string()
    } else if make.is_empty() || (!first.is_empty() && model.to_lowercase().starts_with(&first)) {
        model.to_string()
    } else {
        format!("{make} {model}")
    }
}

/// Zahl mit höchstens `dec` Nachkommastellen, ohne „,0“, Dezimalzeichen der Oberflächensprache.
fn num(v: f64, dec: usize) -> String {
    let s = format!("{v:.dec$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if crate::i18n::lang() == crate::i18n::Lang::De { s.replace('.', ",") } else { s }
}

/// Belichtungszeit: „1/250 s“ unter einer halben Sekunde, sonst „0,5 s“, „2 s“.
fn shutter_text(t: f64) -> String {
    if t < 0.5 {
        format!("1/{} s", (1.0 / t).round() as u64)
    } else {
        format!("{} s", num(t, 1))
    }
}

/// Liest die Erstellungszeit aus dem `mvhd`-Atom (UTC seit 1904) eines
/// QuickTime/MP4-Videos und rechnet sie in lokale Zeit um.
fn read_video(path: &Path) -> Option<Meta> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let moov = find_atom(&mut file, 0, file_len, b"moov")?;
    let mvhd = find_atom(&mut file, moov.0, moov.1, b"mvhd")?;
    file.seek(SeekFrom::Start(mvhd.0)).ok()?;
    let mut buf = [0u8; 12];
    file.read_exact(&mut buf).ok()?;
    let secs = if buf[0] == 1 {
        u64::from_be_bytes(buf[4..12].try_into().ok()?)
    } else {
        u32::from_be_bytes(buf[4..8].try_into().ok()?) as u64
    };
    // Sekunden zwischen 1904-01-01 und 1970-01-01
    const EPOCH_DIFF: i64 = 2_082_844_800;
    let unix = secs as i64 - EPOCH_DIFF;
    let taken = if secs == 0 || unix < 0 {
        None
    } else {
        let utc = Utc.timestamp_opt(unix, 0).single()?;
        Some(utc.with_timezone(&Local).naive_local())
    };
    Some(Meta { taken, ..Default::default() })
}

/// Sucht ein Atom innerhalb [start, end) und gibt (Inhaltsbeginn, Inhaltsende) zurück.
fn find_atom(file: &mut File, start: u64, end: u64, name: &[u8; 4]) -> Option<(u64, u64)> {
    let mut pos = start;
    while pos + 8 <= end {
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr).ok()?;
        let mut size = u32::from_be_bytes(hdr[0..4].try_into().ok()?) as u64;
        let mut header_len = 8;
        if size == 1 {
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext).ok()?;
            size = u64::from_be_bytes(ext);
            header_len = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header_len {
            return None;
        }
        if &hdr[4..8] == name {
            return Some((pos + header_len, (pos + size).min(end)));
        }
        pos += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shooting_formatting() {
        assert_eq!(shutter_text(1.0 / 250.0), "1/250 s");
        assert_eq!(shutter_text(1.0 / 3.0), "1/3 s");
        assert_eq!(shutter_text(0.5), "0,5 s");
        assert_eq!(shutter_text(2.0), "2 s");
        assert_eq!(num(33.0, 1), "33");
        assert_eq!(num(0.66666, 1), "0,7");
        assert_eq!(camera_name("FUJIFILM", "X-T5"), "FUJIFILM X-T5");
        assert_eq!(camera_name("Canon", "Canon EOS R5"), "Canon EOS R5");
        assert_eq!(camera_name("", "iPhone"), "iPhone");
        assert_eq!(camera_name("NIKON CORPORATION", "NIKON Z 6"), "NIKON Z 6");
        assert_eq!(camera_name("OLYMPUS CORPORATION", "E-M1MarkII"), "OLYMPUS E-M1MarkII");
        assert_eq!(camera_name("RICOH IMAGING COMPANY, LTD.", "PENTAX K-1"), "RICOH PENTAX K-1");
        assert_eq!(camera_name("OM Digital Solutions", "OM-1"), "OM-1");
    }
}
