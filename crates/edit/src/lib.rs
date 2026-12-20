//! Kleine Bildbearbeitung für fotoViewer und fotoLib.
//!
//! * [`batch`] – mehrere Dateien drehen, spiegeln oder reparieren und gleich speichern
//! * [`decode`] – Bilddateien in voller Auflösung laden (JPEG/eingebettetes JPEG, gängige
//!   Rasterformate, sonst Windows Imaging Component für HEIF und RAWs)
//! * [`ops`] – Bearbeitungsschritte und Speichern, ohne Oberfläche
//! * [`repair`] – beschädigte Bilder reparieren (Versatz und Farbstich ab einer Bruchstelle),
//!   bei JPEGs verlustfrei über [`jpegfix`]; [`repair_source`] rechnet für das
//!   Reparaturfenster mit einer von Hand geänderten Liste von Bruchstellen
//! * [`RepairWindow`] – Fenster „Bild reparieren“: Standard-Reparatur und Nachstellen von
//!   Hand, mehrere Fotos nacheinander
//! * [`Editor`] – Zuschneiden mit Seitenverhältnis, Horizont-Werkzeug und Feinausrichten,
//!   90°-Drehen, Spiegeln, Reparieren; Leiste über dem Bild, Rahmen auf dem Bild, Tasten. Die Schritte
//!   rechnen im Hintergrund auf dem Original; das Programm zeigt das Ergebnis
//!   ([`Editor::texture`]) statt des Fotos und bekommt Speichern/Fehler als [`Event`].
//!
//! Wo das Bild liegt, wie gezoomt wird und was nach dem Speichern passiert (Ordner neu
//! einlesen, Rückfrage bei ungespeicherten Änderungen), bleibt beim Programm.

pub mod batch;
pub mod decode;
mod editor;
pub mod jpegfix;
pub mod repair;
pub mod repair_source;
mod repair_window;
pub mod ops;

pub use editor::{paint_image_rotated, Colors, Editor, Event};
pub use repair_window::{RepairEvent, RepairWindow};

use egui::ColorImage;
use image::DynamicImage;

/// Größte Texturkante; größere Ergebnisse werden für die Anzeige verkleinert.
pub const MAX_TEXTURE: u32 = 16384;

/// Bild → egui-Bild (RGB ohne Umweg über RGBA, wenn möglich).
pub fn to_color_image(img: &DynamicImage) -> ColorImage {
    let size = [img.width() as usize, img.height() as usize];
    match img {
        DynamicImage::ImageRgb8(rgb) => ColorImage::from_rgb(size, rgb.as_raw()),
        DynamicImage::ImageRgba8(rgba) => ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        other if !other.color().has_alpha() => ColorImage::from_rgb(size, other.to_rgb8().as_raw()),
        other => ColorImage::from_rgba_unmultiplied(size, other.to_rgba8().as_raw()),
    }
}
