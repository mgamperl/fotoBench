//! Fokuspunkt aus der Fujifilm-MakerNote.
//!
//! Tags (exiftool, FujiFilm-Tabelle):
//! * `0x1021 FocusMode` – 0 Auto, 1 Manuell
//! * `0x1022 AFMode` – 0 kein, 1 Einzelpunkt, 256 Zone, 512 Weit/Tracking
//! * `0x1023 FocusPixel` – int16u[2], X/Y des Fokuspunkts
//!
//! Die Koordinaten beziehen sich auf das ungedrehte Sensorbild in voller
//! Auflösung (X-T5: 7728×5152, gegen Testaufnahmen geprüft). Die
//! Rahmengröße wird aus EXIF `PixelXDimension` des JPG genommen, wenn es
//! volle Auflösung hat, sonst aus den Fuji-Sensordaten ([`frame_for_model`]).

use std::io::Cursor;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Focus {
    /// Fokuspunkt im ungedrehten Sensorbild (Pixel).
    pub x: u32,
    pub y: u32,
    /// Bezugsrahmen der Koordinaten (ungedreht).
    pub frame_w: u32,
    pub frame_h: u32,
    /// EXIF-Orientierung (1, 3, 6, 8 …).
    pub orientation: u16,
    pub focus_mode: Option<u16>,
    pub af_mode: Option<u16>,
}

impl Focus {
    /// Fokuspunkt relativ (0..1) im gedrehten (angezeigten) Bild.
    pub fn relative(&self) -> (f32, f32) {
        let u = (self.x as f32 / self.frame_w.max(1) as f32).clamp(0.0, 1.0);
        let v = (self.y as f32 / self.frame_h.max(1) as f32).clamp(0.0, 1.0);
        match self.orientation {
            2 => (1.0 - u, v),
            3 => (1.0 - u, 1.0 - v),
            4 => (u, 1.0 - v),
            5 => (v, u),
            6 => (1.0 - v, u),
            7 => (1.0 - v, 1.0 - u),
            8 => (v, 1.0 - u),
            _ => (u, v),
        }
    }

    pub fn is_manual(&self) -> bool {
        self.focus_mode == Some(1)
    }
}

/// Sensorgröße (volle Auflösung, 3:2) bekannter Fuji-Modelle.
pub fn frame_for_model(model: &str) -> Option<(u32, u32)> {
    let m = model.to_ascii_uppercase();
    let m = m.trim();
    Some(match m {
        "X-T5" | "X-H2" | "X-T50" | "X100VI" | "X-E5" => (7728, 5152),
        "X-S20" | "X-M5" | "X-H2S" | "X-T4" | "X-T3" | "X-S10" | "X-E4" | "X-PRO3" | "X100V" | "X-T30" | "X-T30 II" => (6240, 4160),
        _ => return None,
    })
}

/// Liest den Fokuspunkt aus JPG oder RAF. `None`, wenn kein Fuji-Bild oder kein Fokuspunkt.
pub fn read(path: &Path) -> Option<Focus> {
    let bytes = crate::preview::source_jpeg(path).ok()??;
    // Die EXIF-Daten stehen am Anfang; nur den Kopf parsen.
    let head = &bytes[..bytes.len().min(512 * 1024)];
    from_jpeg(head)
}

pub fn from_jpeg(jpeg: &[u8]) -> Option<Focus> {
    let exif = exif::Reader::new().read_from_container(&mut Cursor::new(jpeg)).ok()?;
    let field = exif.get_field(exif::Tag::MakerNote, exif::In::PRIMARY)?;
    let exif::Value::Undefined(note, _) = &field.value else { return None };
    let tags = parse_makernote(note)?;
    let (x, y) = tags.focus_pixel?;
    let uint = |tag: exif::Tag| exif.get_field(tag, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0));
    let orientation = uint(exif::Tag::Orientation).unwrap_or(1) as u16;
    let model = exif
        .get_field(exif::Tag::Model, exif::In::PRIMARY)
        .map(|f| match &f.value {
            exif::Value::Ascii(v) => v.first().map(|s| String::from_utf8_lossy(s).trim_end_matches('\0').to_string()).unwrap_or_default(),
            _ => String::new(),
        })
        .unwrap_or_default();
    let pixel = (uint(exif::Tag::PixelXDimension), uint(exif::Tag::PixelYDimension));
    let (frame_w, frame_h) = match (frame_for_model(&model), pixel) {
        (Some(f), _) => f,
        (None, (Some(w), Some(h))) => {
            // Abmessungen sind ggf. schon gedreht; Bezug ist das ungedrehte Bild (Querformat).
            (w.max(h), w.min(h))
        }
        _ => return None,
    };
    Some(Focus { x: x as u32, y: y as u32, frame_w, frame_h, orientation, focus_mode: tags.focus_mode, af_mode: tags.af_mode })
}

#[derive(Default, Debug)]
struct FujiTags {
    focus_pixel: Option<(u16, u16)>,
    focus_mode: Option<u16>,
    af_mode: Option<u16>,
}

/// Fuji-MakerNote: "FUJIFILM", u32 LE Offset der IFD; Offsets relativ zum MakerNote-Anfang, Little Endian.
fn parse_makernote(note: &[u8]) -> Option<FujiTags> {
    if note.len() < 14 || &note[..8] != b"FUJIFILM" {
        return None;
    }
    let u16_at = |o: usize| note.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| note.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let ifd = u32_at(8)? as usize;
    let count = u16_at(ifd)? as usize;
    let mut tags = FujiTags::default();
    for i in 0..count.min(512) {
        let e = ifd + 2 + i * 12;
        let tag = u16_at(e)?;
        let typ = u16_at(e + 2)?;
        let n = u32_at(e + 4)?;
        let short = |k: usize| if typ == 3 { u16_at(e + 8 + 2 * k) } else { None };
        match tag {
            0x1021 if n >= 1 => tags.focus_mode = short(0),
            0x1022 if n >= 1 => tags.af_mode = short(0),
            0x1023 if n == 2 => tags.focus_pixel = short(0).zip(short(1)),
            _ => {}
        }
    }
    Some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(entries: &[(u16, u16, u32, [u8; 4])]) -> Vec<u8> {
        let mut v = b"FUJIFILM".to_vec();
        v.extend_from_slice(&12u32.to_le_bytes());
        v.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (t, ty, n, val) in entries {
            v.extend_from_slice(&t.to_le_bytes());
            v.extend_from_slice(&ty.to_le_bytes());
            v.extend_from_slice(&n.to_le_bytes());
            v.extend_from_slice(val);
        }
        v
    }

    #[test]
    fn parses_focus_pixel() {
        let px = [0x18, 0x0F, 0x10, 0x0A]; // 3864, 2576
        let n = note(&[(0x1021, 3, 1, [0, 0, 0, 0]), (0x1022, 3, 1, [1, 0, 0, 0]), (0x1023, 3, 2, px)]);
        let t = parse_makernote(&n).unwrap();
        assert_eq!(t.focus_pixel, Some((3864, 2576)));
        assert_eq!(t.af_mode, Some(1));
        assert_eq!(t.focus_mode, Some(0));
    }

    #[test]
    fn relative_with_orientation() {
        let f = Focus { x: 1000, y: 500, frame_w: 4000, frame_h: 2000, orientation: 1, focus_mode: None, af_mode: None };
        assert_eq!(f.relative(), (0.25, 0.25));
        let r = Focus { orientation: 6, ..f }.relative(); // 90° im Uhrzeigersinn
        assert_eq!(r, (0.75, 0.25));
        let r = Focus { orientation: 8, ..f }.relative();
        assert_eq!(r, (0.25, 0.75));
    }
}
