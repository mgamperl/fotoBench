//! Gemeinsame Gestaltung von fotoSync, fotoLib und fotoViewer.
//!
//! Nur Werte, keine UI-Abhängigkeit: Farben als `[u8; 3]` (sRGB), Abstände und
//! Schriftgrößen in logischen Punkten. Jedes Programm übersetzt sie in sein
//! UI-Toolkit (fotoRating: `crates/fotorating/src/style.rs`).
//!
//! Leitlinie: dunkles, neutrales Grau wie in Bildbearbeitungen (Farben im Bild
//! sollen nicht von der Oberfläche beeinflusst werden), wenig Kontrastsprünge,
//! eine Akzentfarbe je Programm, Signalfarben nur für Bedeutungen.

/// sRGB-Farbe.
pub type Rgb = [u8; 3];

/// Neutrale Flächen und Text (dunkles Theme).
pub mod color {
    use super::Rgb;

    /// Hintergrund hinter den Fotos (Galerie, Einzelbild): fast neutral, leicht dunkler als die Panels.
    pub const CANVAS: Rgb = [24, 25, 27];
    /// Bildfläche in Einzelbild und Vergleich.
    pub const IMAGE_BG: Rgb = [16, 17, 18];
    /// Wählbarer Bildhintergrund „Grau“ (neutrales Mittelgrau, zum Beurteilen von Helligkeit).
    pub const IMAGE_BG_GREY: Rgb = [119, 119, 119];
    /// Wählbarer Bildhintergrund „Weiß“ (wie Papier, leicht gedämpft).
    pub const IMAGE_BG_WHITE: Rgb = [242, 242, 242];
    /// Kopf-, Seiten- und Statusleisten.
    pub const PANEL: Rgb = [32, 33, 36];
    /// Karten, Eingabefelder, Schaltflächen im Ruhezustand.
    pub const SURFACE: Rgb = [42, 44, 48];
    /// Schaltflächen unter der Maus, Menüs, Fenster.
    pub const SURFACE_HOVER: Rgb = [54, 56, 61];
    /// Gedrückt / ausgewählt (ohne Akzent).
    pub const SURFACE_ACTIVE: Rgb = [66, 69, 75];
    /// Trennlinien und Rahmen.
    pub const BORDER: Rgb = [52, 54, 58];
    /// Haupttext.
    pub const TEXT: Rgb = [226, 228, 232];
    /// Nebentext (Datum, Kamera, Zähler).
    pub const TEXT_MUTED: Rgb = [150, 154, 162];
    /// Sehr zurückhaltend (leere Sterne, Platzhalter).
    pub const TEXT_FAINT: Rgb = [96, 99, 106];
    /// Abdunklung hinter Überlagerungen (mit [`super::OVERLAY_ALPHA`]).
    pub const SCRIM: Rgb = [8, 9, 10];
}

/// Akzentfarbe je Programm (Auswahl, aktive Schalter, Logo).
pub mod accent {
    use super::Rgb;

    /// fotoSync: Blau wie das Kamera-Symbol im Tray.
    pub const FOTOSYNC: Rgb = [52, 120, 200];
    /// fotoRating: Gold/Orange wie der Stern im Logo.
    pub const FOTORATING: Rgb = [240, 165, 40];
    /// fotoViewer: Türkis.
    pub const FOTOVIEWER: Rgb = [40, 170, 160];
    /// fujiSims – Filmgrün
    pub const FUJISIMS: Rgb = [70, 175, 110];
}

/// Signalfarben mit fester Bedeutung, in allen Programmen gleich.
pub mod signal {
    use super::Rgb;

    /// Sterne.
    pub const RATING: Rgb = [245, 190, 50];
    /// Pick / erfolgreich.
    pub const PICK: Rgb = [92, 196, 110];
    /// Reject / Fehler.
    pub const REJECT: Rgb = [242, 104, 92];
    /// „zu löschen“.
    pub const DELETE: Rgb = [190, 110, 235];
    /// Warnung / mittelmäßig.
    pub const WARNING: Rgb = [232, 150, 70];
    /// Information / RAW-Hinweis.
    pub const INFO: Rgb = [110, 165, 245];
    /// Fokusrahmen (Autofokus).
    pub const FOCUS: Rgb = [120, 230, 120];
    /// NSFW-Markierung.
    pub const NSFW: Rgb = [230, 110, 60];
}

/// Farbmarkierungen (Lightroom-Farbbeschriftungen, `xmp::ColorLabel`).
pub mod label {
    use super::Rgb;

    pub const RED: Rgb = [226, 61, 61];
    pub const YELLOW: Rgb = [240, 200, 40];
    pub const GREEN: Rgb = [70, 180, 80];
    pub const BLUE: Rgb = [60, 130, 230];
    pub const PURPLE: Rgb = [160, 90, 210];
    /// Rand um den Farbpunkt (damit Gelb auf hellem Bild sichtbar bleibt).
    pub const OUTLINE: Rgb = [16, 17, 18];
    /// Anteil der Markierungsfarbe an der Kachelfläche in der Galerie (dezent, das Bild bleibt
    /// der Blickfang).
    pub const TINT: f32 = 0.15;
}

/// Abstände (logische Punkte), 4er-Raster.
pub mod space {
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;
}

/// Eckenradien.
pub mod radius {
    pub const SMALL: f32 = 4.0;
    pub const MEDIUM: f32 = 6.0;
    pub const LARGE: f32 = 10.0;
    /// Pillen (Schalter, Chips): halbe Höhe.
    pub const PILL: f32 = 99.0;
}

/// Schriftgrößen (logische Punkte).
pub mod font {
    /// Kleingedrucktes: Dateinamen unter Miniaturen, Zoomstufe.
    pub const SMALL: f32 = 12.5;
    /// Abschnittsüberschriften in Großbuchstaben, Statusleiste.
    pub const CAPTION: f32 = 13.5;
    /// Normaler Text, Schaltflächen.
    pub const BODY: f32 = 14.0;
    /// Überschriften in Fenstern.
    pub const HEADING: f32 = 17.0;
    /// Programmname, große Hinweise.
    pub const TITLE: f32 = 20.0;
    /// Bewertung groß über dem Bild.
    pub const OVERLAY: f32 = 22.0;
    /// Bevorzugte Schrift (Windows), Rückfall: eingebaute Schrift des Toolkits.
    pub const FAMILY: &str = "Segoe UI";
    pub const FAMILY_SEMIBOLD: &str = "Segoe UI Semibold";
}

/// Feste Größen von Bedienelementen.
pub mod size {
    /// Höhe der Kopfleiste.
    pub const TOOLBAR: f32 = 44.0;
    /// Höhe der Statusleiste.
    pub const STATUSBAR: f32 = 30.0;
    /// Mindesthöhe klickbarer Elemente.
    pub const CONTROL: f32 = 28.0;
    /// Breite der Seitenleiste.
    pub const SIDEBAR: f32 = 290.0;
    /// Standardhöhe des Filmstreifens unter Einzelbild und Vergleich.
    pub const FILMSTRIP: f32 = 92.0;
}

/// Deckkraft (0–255) der Abdunklung hinter Hilfen und Dialogen.
pub const OVERLAY_ALPHA: u8 = 200;
/// Deckkraft (0–255) von Beschriftungs-Hintergründen über Fotos.
pub const LABEL_ALPHA: u8 = 170;

/// Mischt zwei Farben (`t` = 0 → `a`, 1 → `b`).
pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relative Leuchtdichte nach WCAG.
    fn lum(c: Rgb) -> f32 {
        let f = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    }
    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn readable() {
        // Text auf allen Flächen mindestens WCAG AA (4.5:1), Nebentext 4.5:1 auf Panels
        for bg in [color::CANVAS, color::PANEL, color::SURFACE, color::SURFACE_HOVER] {
            assert!(contrast(color::TEXT, bg) >= 7.0, "{bg:?}");
        }
        assert!(contrast(color::TEXT_MUTED, color::PANEL) >= 4.5);
        for s in [signal::RATING, signal::PICK, signal::REJECT, signal::DELETE, accent::FOTORATING] {
            assert!(contrast(s, color::PANEL) >= 4.5, "{s:?}");
        }
    }

    #[test]
    fn mixing() {
        assert_eq!(mix([0, 0, 0], [200, 100, 50], 0.5), [100, 50, 25]);
        assert_eq!(mix([1, 2, 3], [9, 9, 9], 0.0), [1, 2, 3]);
    }
}
