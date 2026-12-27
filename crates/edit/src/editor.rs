//! Bearbeitungszustand mit Oberfläche: Zuschnitt-Rahmen, Horizont-Linie, Leisten, Tasten.
//!
//! Ablauf: [`Editor::start_crop`] zeigt den Rahmen über dem Foto; „Übernehmen“ (Enter)
//! rechnet den Zuschnitt (gedreht: Geraderichten) im Hintergrund auf dem Original. Drehen
//! und Spiegeln wirken sofort. Danach zeigt das Programm [`Editor::texture`] statt des
//! Fotos, bis gespeichert oder verworfen wird. [`Editor::poll`] holt Ergebnisse ab.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use egui::{Color32, ColorImage, FontId, Key, Modifiers, Pos2, Rect, RichText, Stroke, TextureHandle, TextureOptions, pos2, vec2};
use fotocore::{i18n, tk, tr};
use image::DynamicImage;

use crate::ops::{self, Op};

/// Farben des Programms.
#[derive(Debug, Clone, Copy)]
pub struct Colors {
    /// Hervorhebung („Bearbeitet:“)
    pub accent: Color32,
    /// Horizont-Linie
    pub line: Color32,
}

/// Wohin gespeichert wird.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// Original überschreiben (die alte Datei kommt in den Papierkorb)
    Original,
    /// Kopie `<name>_bearbeitet.<ext>` neben dem Original
    Copy,
    /// Frei gewählte Datei („Speichern unter …“)
    As(PathBuf),
}

/// Rückmeldung an das Programm (aus [`Editor::poll`]).
pub enum Event {
    /// Ein Schritt ist fertig gerechnet (Programm setzt z. B. den Zoom zurück).
    Edited,
    /// Gespeichert: Ziel und ob das Original überschrieben wurde.
    Saved { dest: PathBuf, overwritten: bool },
    /// Fehler beim Bearbeiten oder Speichern (für die Statuszeile, schon übersetzt).
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Handle {
    Move,
    New,
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

struct Crop {
    /// normiert 0..1
    r: Rect,
    /// Seitenverhältnis Breite/Höhe in Pixeln, `None` = frei
    aspect: Option<f32>,
    drag: Option<(Handle, Rect, Pos2)>,
    /// Ausrichten: Drehung in Grad (positiv = im Uhrzeigersinn), ±45°
    angle: f32,
    /// Horizont-Werkzeug aktiv: Linie ziehen statt Rahmen
    leveling: bool,
    /// gerade gezogene Horizontlinie (Bildschirmkoordinaten)
    level_line: Option<(Pos2, Pos2)>,
}

impl Crop {
    fn full() -> Crop {
        Crop { r: Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), aspect: None, drag: None, angle: 0.0, leveling: false, level_line: None }
    }
}

struct EditState {
    source: PathBuf,
    image: Option<Arc<DynamicImage>>,
    tex: Option<TextureHandle>,
    busy: bool,
    steps: Vec<String>,
    /// je Schritt der Bearbeitungsschritt (`None` = Reparatur), parallel zu `steps`
    ops: Vec<Option<Op>>,
    /// Ergebnis ist eine verlustfrei reparierte JPEG-Datei (nur „Reparieren“ als einziger
    /// Schritt): beim Speichern als JPEG diese Bytes schreiben statt neu zu komprimieren
    lossless: Option<Arc<Vec<u8>>>,
}

/// Ergebnis eines Hintergrundschritts: Bild, Anzeige, ggf. verlustfreie JPEG-Datei.
type Edited = (Arc<DynamicImage>, Arc<ColorImage>, Option<Arc<Vec<u8>>>);

/// Fehlertext der Reparatur, wenn nichts gefunden wurde (wird nicht als Fehler gemeldet).
const NOTHING_FOUND: &str = "\u{0}nichts";

enum Msg {
    Edited(Result<Edited, String>),
    Saved(Result<PathBuf, String>, bool),
}

/// Ergebnis für die Anzeige vorbereiten (große Bilder verkleinert).
fn shown(out: DynamicImage, lossless: Option<Arc<Vec<u8>>>) -> Edited {
    let max = crate::MAX_TEXTURE;
    let small = if out.width().max(out.height()) > max { out.thumbnail(max, max) } else { out.clone() };
    (Arc::new(out), Arc::new(crate::to_color_image(&small)), lossless)
}

/// Bearbeitung des gerade angezeigten Fotos (eines Fensters).
pub struct Editor {
    crop: Option<Crop>,
    edit: Option<EditState>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    /// zum Neuzeichnen, wenn ein Hintergrundschritt fertig ist (aus [`Editor::poll`])
    ctx: Option<egui::Context>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    pub fn new() -> Editor {
        let (tx, rx) = mpsc::channel();
        Editor { crop: None, edit: None, tx, rx, ctx: None }
    }

    /// Zuschneiden (Rahmen) ist offen.
    pub fn cropping(&self) -> bool {
        self.crop.is_some()
    }

    /// Es gibt einen Bearbeitungsstand (auch wenn er noch rechnet).
    pub fn edited(&self) -> bool {
        self.edit.is_some()
    }

    /// Ungespeicherte Änderungen (Rückfrage vor dem Wegblättern).
    pub fn has_changes(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| e.image.is_some() || e.busy)
    }

    /// Ein Schritt rechnet gerade.
    pub fn busy(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| e.busy)
    }

    /// Ergebnis liegt vor und kann gespeichert werden.
    pub fn ready(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| e.image.is_some() && !e.busy)
    }

    /// Bearbeitete Datei.
    pub fn source(&self) -> Option<&Path> {
        self.edit.as_ref().map(|e| e.source.as_path())
    }

    /// Lässt sich die bearbeitete Datei im eigenen Format überschreiben?
    pub fn can_overwrite(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| ops::can_overwrite(&e.source))
    }

    /// Ginge das Original beim Überschreiben endgültig verloren (kein Papierkorb)?
    pub fn overwrite_is_permanent(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| ops::overwrite_is_permanent(&e.source))
    }

    /// Tooltip für „Speichern“ (Original überschreiben).
    pub fn overwrite_hint(&self) -> &'static str {
        if !self.can_overwrite() {
            tr!("Dieses Format kann nicht überschrieben werden – als Kopie oder unter neuem Namen speichern")
        } else if self.overwrite_is_permanent() {
            tr!("Original überschreiben – dieses Laufwerk hat keinen Papierkorb, die alte Fassung geht endgültig verloren")
        } else {
            tr!("Original überschreiben – die alte Fassung kommt in den Papierkorb")
        }
    }

    /// „Speichern unter …“: Dateiauswahl (Ordner des Originals, Name der Kopie) und speichern.
    /// Abbrechen in der Auswahl ist kein Fehler.
    pub fn save_as_dialog(&mut self) -> Result<(), String> {
        let Some(src) = self.edit.as_ref().map(|e| e.source.clone()) else { return Err(tr!("Nichts zu speichern.").to_string()) };
        let suggested = ops::copy_path(&src);
        // gilt bis zum Ende der Funktion, also solange der Dialog offen ist
        let _front = fotocore::os::dialog_in_front();
        let mut dlg = rfd::FileDialog::new()
            .set_title(tr!("Bearbeitetes Bild speichern unter"))
            .add_filter("JPEG", &["jpg", "jpeg"])
            .add_filter("PNG", &["png"])
            .add_filter("TIFF", &["tif", "tiff"])
            .add_filter("WebP", &["webp"])
            .add_filter("BMP", &["bmp"]);
        if let Some(dir) = src.parent() {
            dlg = dlg.set_directory(dir);
        }
        if let Some(name) = suggested.file_name() {
            dlg = dlg.set_file_name(name.to_string_lossy());
        }
        match dlg.save_file() {
            Some(p) => self.save_to(Target::As(p)),
            None => Ok(()),
        }
    }

    /// Bearbeitetes Bild (Textur) und seine Größe in Pixeln – statt des Fotos anzeigen.
    pub fn texture(&self) -> Option<(&TextureHandle, [usize; 2])> {
        let e = self.edit.as_ref()?;
        let t = e.tex.as_ref()?;
        let size = e.image.as_ref().map(|i| [i.width() as usize, i.height() as usize]).unwrap_or(t.resolution());
        Some((t, size))
    }

    /// Drehung des Rahmens (Grad) – das Programm zeichnet das Foto so gedreht.
    pub fn angle(&self) -> f32 {
        self.crop.as_ref().map_or(0.0, |c| c.angle)
    }

    /// Die bisherigen Bearbeitungsschritte mit Beschriftung (ohne eine Reparatur).
    pub fn steps(&self) -> Vec<(Op, String)> {
        self.edit.as_ref().map(|e| e.ops.iter().zip(&e.steps).filter_map(|(o, s)| o.map(|o| (o, s.clone()))).collect()).unwrap_or_default()
    }

    /// Bearbeitung auf einem vorgegebenen Bild beginnen (z. B. dem reparierten Foto statt der
    /// Datei `source`) und die Schritte `steps` darauf erneut anwenden – im Hintergrund.
    pub fn start_from(&mut self, source: &Path, image: DynamicImage, steps: Vec<(Op, String)>) {
        self.crop = None;
        let (ops, labels): (Vec<Op>, Vec<String>) = steps.into_iter().unzip();
        self.edit = Some(EditState { source: source.to_path_buf(), image: None, tex: None, busy: true, steps: labels, ops: ops.iter().copied().map(Some).collect(), lossless: None });
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let out = ops.iter().fold(image, |img, op| ops::apply(&img, *op));
            let _ = tx.send(Msg::Edited(Ok(shown(out, None))));
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }

    /// Alles verwerfen (Rahmen und Bearbeitung).
    pub fn discard(&mut self) {
        self.crop = None;
        self.edit = None;
    }

    /// Zuschneiden beenden, ohne es anzuwenden.
    pub fn cancel_crop(&mut self) {
        self.crop = None;
    }

    /// Zuschneiden beginnen (ganzes Bild ausgewählt). Nicht, solange ein Schritt rechnet.
    pub fn start_crop(&mut self) {
        if !self.busy() {
            self.crop = Some(Crop::full());
        }
    }

    /// Horizont-Werkzeug direkt beginnen (Zuschneiden mit gezogener Linie).
    pub fn start_leveling(&mut self) {
        self.start_crop();
        if let Some(c) = &mut self.crop {
            c.leveling = true;
        }
    }

    /// Bearbeitungsschritt im Hintergrund auf `source` (bzw. dem bisherigen Ergebnis).
    pub fn start_op(&mut self, source: &Path, op: Op, label: String) {
        if self.busy() {
            return;
        }
        // anderes Foto: neu anfangen
        if self.edit.as_ref().is_some_and(|e| e.source != source) {
            self.edit = None;
        }
        let e = self.edit.get_or_insert_with(|| EditState { source: source.to_path_buf(), image: None, tex: None, busy: false, steps: Vec::new(), ops: Vec::new(), lossless: None });
        e.busy = true;
        e.steps.push(label);
        e.ops.push(Some(op));
        e.lossless = None;
        let base = e.image.clone();
        let source = e.source.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<_> {
                let base = match base {
                    Some(b) => b,
                    None => Arc::new(crate::decode::decode(&source)?),
                };
                let out = ops::apply(&base, op);
                Ok(shown(out, None))
            })()
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Edited(result));
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }

    /// Beschädigte Stelle reparieren (Versatz und Farbstich ab einer Bruchstelle, siehe
    /// [`crate::repair`]). Als erster Schritt bei JPEGs verlustfrei in den Bilddaten, sonst
    /// auf den Pixeln. Findet sich nichts, kommt eine Meldung und es bleibt alles, wie es war.
    pub fn repair(&mut self, source: &Path) {
        if self.busy() {
            return;
        }
        if self.edit.as_ref().is_some_and(|e| e.source != source) {
            self.edit = None;
        }
        let e = self.edit.get_or_insert_with(|| EditState { source: source.to_path_buf(), image: None, tex: None, busy: false, steps: Vec::new(), ops: Vec::new(), lossless: None });
        e.busy = true;
        e.steps.push(tr!("Repariert").to_string());
        e.ops.push(None);
        let base = e.image.clone();
        let source = e.source.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = match crate::repair::repair_path(&source, base.as_deref()) {
                Ok(Some(r)) => {
                    log::info!("Reparatur von {}: {} Bruchstelle(n), verlustfrei: {}", source.display(), r.breaks, r.jpeg.is_some());
                    Ok(shown(r.image, r.jpeg.map(Arc::new)))
                }
                Ok(None) => Err(NOTHING_FOUND.to_string()),
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send(Msg::Edited(result));
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
    }

    /// Um 90° drehen (1 = rechts, 3 = links). Im Zuschneiden bleibt der Rahmen offen.
    pub fn rotate90(&mut self, source: &Path, quarters: u8) {
        if self.busy() {
            return;
        }
        let label = if quarters == 1 { tr!("90° rechts gedreht") } else { tr!("90° links gedreht") };
        self.start_op(source, Op::Rotate90 { quarters }, label.into());
        if let Some(c) = &mut self.crop {
            c.r = Crop::full().r;
            c.aspect = c.aspect.map(|a| 1.0 / a);
            c.angle = 0.0;
            c.level_line = None;
        }
    }

    /// Spiegeln (horizontal = links/rechts). Im Zuschneiden bleibt der Rahmen offen.
    pub fn flip(&mut self, source: &Path, horizontal: bool) {
        if self.busy() {
            return;
        }
        let label = if horizontal { tr!("Horizontal gespiegelt") } else { tr!("Vertikal gespiegelt") };
        self.start_op(source, Op::Flip { horizontal }, label.into());
        if let Some(c) = &mut self.crop {
            c.r = Crop::full().r;
            c.angle = 0.0;
            c.level_line = None;
        }
    }

    /// Seitenverhältnis des Rahmens (`None` = frei); `size` = Bildgröße in Pixeln.
    pub fn set_aspect(&mut self, aspect: Option<f32>, size: [usize; 2]) {
        let (w, h) = (size[0] as f32, size[1] as f32);
        let Some(crop) = &mut self.crop else { return };
        crop.aspect = aspect;
        if crop.angle.abs() > 0.001 {
            let a = aspect.unwrap_or(w / h);
            let (nw, nh) = ops::inscribed(crop.angle, w, h, a);
            crop.r = Rect::from_center_size(pos2(0.5, 0.5), vec2(nw, nh));
        } else if let Some(a) = aspect {
            // größtes zentriertes Rechteck mit diesem Seitenverhältnis
            let (mut cw, mut ch) = (w, w / a);
            if ch > h {
                ch = h;
                cw = h * a;
            }
            crop.r = Rect::from_center_size(pos2(0.5, 0.5), vec2(cw / w, ch / h));
        }
    }

    /// Ausrichtungswinkel setzen; der Rahmen wird auf den größten Ausschnitt ohne leere Ecken gesetzt.
    pub fn set_angle(&mut self, angle: f32, size: [usize; 2]) {
        let Some(c) = &mut self.crop else { return };
        c.angle = ((angle * 10.0).round() / 10.0).clamp(-45.0, 45.0);
        let aspect = c.aspect;
        self.set_aspect(aspect, size);
        if let Some(c) = &mut self.crop
            && c.angle.abs() < 0.001
            && aspect.is_none()
        {
            c.r = Crop::full().r;
        }
    }

    /// Rahmen anwenden (Enter / „Übernehmen“): Zuschnitt bzw. Geraderichten im Hintergrund.
    pub fn apply_crop(&mut self, source: &Path, size: [usize; 2]) {
        let Some(c) = self.crop.take() else { return };
        let r = c.r;
        let (pw, ph) = ((r.width() * size[0] as f32).round(), (r.height() * size[1] as f32).round());
        if c.angle.abs() > 0.001 {
            // Vorzeichen immer zeigen, Dezimaltrenner je Sprache
            let sign = if c.angle >= 0.0 { "+" } else { "" };
            let angle = format!("{sign}{}", i18n::decimal(c.angle as f64, 1));
            let size = format!(" · {pw}×{ph}");
            let label = tr!("Ausgerichtet {angle}°{size}", angle, size);
            self.start_op(source, Op::Straighten { angle: c.angle, x: r.min.x, y: r.min.y, w: r.width(), h: r.height() }, label);
            return;
        }
        if r.width() > 0.999 && r.height() > 0.999 {
            return;
        }
        let label = tr!("Zuschnitt {w}×{h}", w = pw, h = ph);
        self.start_op(source, Op::Crop { x: r.min.x, y: r.min.y, w: r.width(), h: r.height() }, label);
    }

    /// Speichert das Ergebnis: überschreiben oder als Kopie `<name>_bearbeitet.<ext>` neben
    /// dem Original. Läuft im Hintergrund, das Ergebnis kommt als [`Event::Saved`]. Die
    /// Bearbeitung ist danach beendet. `Err`, wenn nichts zu speichern ist oder das Format
    /// nicht überschrieben werden kann.
    pub fn save(&mut self, overwrite: bool) -> Result<(), String> {
        self.save_to(if overwrite { Target::Original } else { Target::Copy })
    }

    /// Speichert das Ergebnis nach `target` (siehe [`Target`]); wie [`Editor::save`].
    pub fn save_to(&mut self, target: Target) -> Result<(), String> {
        let Some(e) = self.edit.as_ref() else { return Err(tr!("Nichts zu speichern.").to_string()) };
        let Some(img) = e.image.clone() else { return Err(tr!("Nichts zu speichern.").to_string()) };
        if e.busy {
            return Err(tr!("Die Bearbeitung rechnet noch.").to_string());
        }
        let src = e.source.clone();
        let dest = match target {
            Target::Original => src.clone(),
            Target::Copy => ops::copy_path(&src),
            Target::As(p) => {
                if !ops::can_overwrite(&p) {
                    let ext = p.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                    return Err(tr!("Als .{ext} kann nicht gespeichert werden – bitte JPG, PNG, TIFF, WebP oder BMP wählen.", ext));
                }
                p
            }
        };
        let overwrite = fotocore::library::path_under(&dest, &src) && fotocore::library::path_under(&src, &dest);
        if overwrite && !ops::can_overwrite(&src) {
            return Err(tr!("Dieses Format kann nicht überschrieben werden – bitte als Kopie speichern.").to_string());
        }
        let lossless = e.lossless.clone();
        self.edit = None;
        self.crop = None;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let jpeg = matches!(fotocore::group::kind_of(&dest), Some(fotocore::group::Kind::Jpeg));
            let result = match lossless {
                // verlustfrei reparierte Datei unverändert schreiben (EXIF usw. sind schon drin)
                Some(bytes) if jpeg => ops::save_bytes(&bytes, &dest),
                _ => {
                    let meta = if jpeg { crate::decode::read_meta(&src) } else { Default::default() };
                    ops::save(&img, &dest, meta)
                }
            };
            let result = result.map(|_| dest).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Saved(result, overwrite));
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
        Ok(())
    }

    /// Pro Frame aufrufen: fertige Schritte übernehmen, Speichern melden.
    pub fn poll(&mut self, ctx: &egui::Context) -> Vec<Event> {
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Edited(Ok((img, color, lossless))) => {
                    if let Some(e) = &mut self.edit {
                        // verlustfrei nur, wenn die Reparatur der erste Schritt war
                        e.lossless = if e.image.is_none() { lossless } else { None };
                        e.tex = Some(ctx.load_texture("fotoedit", (*color).clone(), TextureOptions::LINEAR));
                        e.image = Some(img);
                        e.busy = false;
                        out.push(Event::Edited);
                    }
                }
                Msg::Edited(Err(err)) => {
                    if let Some(e) = &mut self.edit {
                        e.busy = false;
                        e.steps.pop();
                        e.ops.pop();
                        if e.image.is_none() {
                            self.edit = None;
                        }
                    }
                    if err == NOTHING_FOUND {
                        out.push(Event::Error(tr!("Keine beschädigte Stelle gefunden – das Bild sieht heil aus.").to_string()));
                    } else {
                        out.push(Event::Error(tr!("Bearbeiten fehlgeschlagen: {err}", err)));
                    }
                }
                Msg::Saved(Ok(dest), overwritten) => out.push(Event::Saved { dest, overwritten }),
                Msg::Saved(Err(e), _) => out.push(Event::Error(tr!("Speichern fehlgeschlagen: {e}", e))),
            }
        }
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        out
    }

    /// Tasten beim Zuschneiden (Enter, Esc, H, Umschalt+H/V, [ ], X). `true` = Zuschneiden
    /// ist offen – das Programm wertet dann keine eigenen Tasten aus.
    pub fn keys(&mut self, ctx: &egui::Context, source: &Path, size: [usize; 2]) -> bool {
        let Some(crop) = &mut self.crop else { return false };
        let k = |m: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(m, key));
        let none = Modifiers::NONE;
        if k(none, Key::Enter) {
            self.apply_crop(source, size);
        } else if k(none, Key::Escape) {
            if crop.leveling {
                crop.leveling = false;
                crop.level_line = None;
            } else {
                self.crop = None;
            }
        } else if k(Modifiers::SHIFT, Key::H) {
            self.flip(source, true);
        } else if k(Modifiers::SHIFT, Key::V) {
            self.flip(source, false);
        } else if k(none, Key::H) {
            crop.leveling = !crop.leveling;
            crop.level_line = None;
        } else if k(none, Key::OpenBracket) {
            self.rotate90(source, 3);
        } else if k(none, Key::CloseBracket) {
            self.rotate90(source, 1);
        } else if k(none, Key::X)
            && let Some(a) = crop.aspect
        {
            self.set_aspect(Some(1.0 / a), size);
        }
        true
    }

    /// Leiste über dem Bild: beim Zuschneiden Seitenverhältnis, Drehen, Spiegeln, Horizont,
    /// Feinausrichten; sonst „Bearbeitet: …“ mit Verwerfen / Als Kopie speichern / Speichern
    /// (`overwrite` = Speichern über dem Original anbieten). Fehler beim Speichern kommen
    /// als `Err` zurück.
    pub fn bar(&mut self, ui: &mut egui::Ui, source: &Path, size: [usize; 2], colors: Colors) -> Result<(), String> {
        if self.crop.is_some() {
            self.crop_bar(ui, source, size);
            return Ok(());
        }
        let Some(e) = &self.edit else { return Ok(()) };
        let busy = e.busy;
        let ready = e.image.is_some() && !busy;
        let overwrite_ok = ops::can_overwrite(&e.source);
        let overwrite_tip = self.overwrite_hint();
        let steps = e.steps.join(", ");
        let px = e.image.as_ref().map(|i| format!("{} × {} px", i.width(), i.height()));
        let mut act = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Bearbeitet:")).strong().color(colors.accent));
            ui.label(steps);
            if let Some(s) = px {
                ui.label(RichText::new(s).weak());
            }
            if busy {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!busy, egui::Button::new(tr!("Verwerfen"))).clicked() {
                    act = Some(0);
                }
                if ui.add_enabled(ready, egui::Button::new(tr!("Speichern unter …"))).on_hover_text(tr!("Ordner, Name und Format wählen")).clicked() {
                    act = Some(3);
                }
                if ui.add_enabled(ready, egui::Button::new(tr!("Als Kopie speichern"))).on_hover_text(tr!("Neue Datei …_bearbeitet, Original bleibt")).clicked() {
                    act = Some(2);
                }
                if ui.add_enabled(ready && overwrite_ok, egui::Button::new(RichText::new(tr!("Speichern")).strong())).on_hover_text(overwrite_tip).clicked() {
                    act = Some(1);
                }
            });
        });
        match act {
            Some(0) => {
                self.edit = None;
                Ok(())
            }
            Some(1) => self.save(true),
            Some(2) => self.save(false),
            Some(3) => self.save_as_dialog(),
            _ => Ok(()),
        }
    }

    fn crop_bar(&mut self, ui: &mut egui::Ui, source: &Path, size: [usize; 2]) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr!("Zuschneiden")).strong());
            let cur = self.crop.as_ref().and_then(|c| c.aspect);
            let natural = size[0] as f32 / size[1].max(1) as f32;
            // Schlüssel bleiben deutsch (Vergleich unten), übersetzt wird nur die Anzeige
            let options: [(&str, Option<f32>); 6] = [
                (tk!("Frei"), None),
                (tk!("Original"), Some(natural)),
                ("3:2", Some(if natural >= 1.0 { 1.5 } else { 2.0 / 3.0 })),
                ("4:3", Some(if natural >= 1.0 { 4.0 / 3.0 } else { 0.75 })),
                ("16:9", Some(if natural >= 1.0 { 16.0 / 9.0 } else { 9.0 / 16.0 })),
                ("1:1", Some(1.0)),
            ];
            for (label, a) in options {
                let sel = match (cur, a) {
                    (None, None) => true,
                    (Some(x), Some(y)) => (x - y).abs() < 1e-3 || (x - 1.0 / y).abs() < 1e-3 && label != "Original",
                    _ => false,
                };
                if ui.selectable_label(sel, i18n::t(label)).clicked() {
                    self.set_aspect(a, size);
                }
            }
            if let Some(a) = cur
                && ui.button(tr!("Hoch/Quer")).on_hover_text("X").clicked()
            {
                self.set_aspect(Some(1.0 / a), size);
            }
            ui.separator();
            if ui.button(tr!("90° links")).on_hover_text(tr!("Links drehen ( [ )")).clicked() {
                self.rotate90(source, 3);
            }
            if ui.button(tr!("90° rechts")).on_hover_text(tr!("Rechts drehen ( ] )")).clicked() {
                self.rotate90(source, 1);
            }
            if ui.button(tr!("Spiegeln H")).on_hover_text(tr!("Horizontal spiegeln – links und rechts tauschen (Umschalt+H)")).clicked() {
                self.flip(source, true);
            }
            if ui.button(tr!("Spiegeln V")).on_hover_text(tr!("Vertikal spiegeln – oben und unten tauschen (Umschalt+V)")).clicked() {
                self.flip(source, false);
            }
            let leveling = self.crop.as_ref().is_some_and(|c| c.leveling);
            if ui.selectable_label(leveling, tr!("Horizont")).on_hover_text(tr!("Linie entlang des Horizonts ziehen – das Bild wird danach gerade gerichtet (H)")).clicked()
                && let Some(c) = &mut self.crop
            {
                c.leveling = !c.leveling;
                c.level_line = None;
            }
            let mut angle = self.angle();
            let r = ui
                .add(egui::Slider::new(&mut angle, -45.0..=45.0).step_by(0.1).fixed_decimals(1).suffix("°").show_value(true))
                .on_hover_text(tr!("Feinausrichten (Doppelklick: 0°)"));
            if r.changed() {
                self.set_angle(angle, size);
            }
            if r.double_clicked() {
                self.set_angle(0.0, size);
            }
            if let Some(c) = &self.crop {
                ui.label(RichText::new(format!("{:.0} × {:.0} px", c.r.width() * size[0] as f32, c.r.height() * size[1] as f32)).weak());
            }
            ui.separator();
            if ui.button(RichText::new(tr!("Übernehmen")).strong()).on_hover_text("Enter").clicked() {
                self.apply_crop(source, size);
            }
            if ui.button(tr!("Abbrechen")).on_hover_text("Esc").clicked() {
                self.crop = None;
            }
        });
    }

    /// Rahmen bzw. Horizont-Linie über dem Foto. `resp` = Fläche des Fotos (Klicken und
    /// Ziehen), `img` = Lage des (ungedrehten) Fotos auf dem Bildschirm, `size` = Pixel.
    pub fn overlay(&mut self, ui: &mut egui::Ui, resp: &egui::Response, img: Rect, size: [usize; 2], colors: Colors) {
        let view = resp.rect;
        let painter = ui.painter_at(view);
        let mut new_angle = None;
        let Some(crop) = &mut self.crop else { return };
        let (iw, ih) = (size[0] as f32, size[1] as f32);

        // Horizont-Werkzeug: Linie ziehen, danach wird so gedreht, dass sie waagrecht (bzw. senkrecht) ist
        if crop.leveling {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            if resp.drag_started()
                && let Some(p) = ui.ctx().input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
            {
                crop.level_line = Some((p, p));
            }
            if resp.dragged()
                && let (Some((a, _)), Some(p)) = (crop.level_line, resp.interact_pointer_pos())
            {
                crop.level_line = Some((a, p));
            }
            let hint = tr!("Linie entlang des Horizonts (oder einer senkrechten Kante) ziehen – Esc beendet");
            let g = painter.layout_no_wrap(hint.into(), FontId::proportional(14.0), Color32::WHITE);
            let pos = pos2(view.center().x - g.size().x / 2.0, view.top() + 16.0);
            painter.rect_filled(Rect::from_min_size(pos, g.size()).expand(8.0), 6.0, Color32::from_black_alpha(190));
            painter.galley(pos, g, Color32::WHITE);
            if let Some((a, b)) = crop.level_line {
                painter.line_segment([a, b], Stroke::new(4.0, Color32::from_black_alpha(140)));
                painter.line_segment([a, b], Stroke::new(2.0, colors.line));
                painter.circle_filled(a, 4.0, colors.line);
                painter.circle_filled(b, 4.0, colors.line);
            }
            if resp.drag_stopped()
                && let Some((a, b)) = crop.level_line.take()
                && let Some(delta) = level_delta(a, b)
            {
                new_angle = Some(crop.angle + delta);
                crop.leveling = false;
            }
            if let Some(a) = new_angle {
                self.set_angle(a, size);
            }
            return;
        }
        let rotated = crop.angle.abs() > 0.001;
        let angle = crop.angle;
        let to_screen = |p: Pos2| img.min + p.to_vec2() * img.size();
        let to_norm = |p: Pos2| {
            let v = (p - img.min) / img.size();
            pos2(v.x.clamp(0.0, 1.0), v.y.clamp(0.0, 1.0))
        };
        let sr = Rect::from_min_max(to_screen(crop.r.min), to_screen(crop.r.max));
        let full = crop.r.width() > 0.999 && crop.r.height() > 0.999;

        let hit = |p: Pos2| -> Handle {
            let near = |a: f32, b: f32| (a - b).abs() < 12.0;
            let inside_x = p.x > sr.left() - 12.0 && p.x < sr.right() + 12.0;
            let inside_y = p.y > sr.top() - 12.0 && p.y < sr.bottom() + 12.0;
            let (l, r, t, b) = (near(p.x, sr.left()), near(p.x, sr.right()), near(p.y, sr.top()), near(p.y, sr.bottom()));
            match (l, r, t, b) {
                (true, _, true, _) => Handle::NW,
                (_, true, true, _) => Handle::NE,
                (true, _, _, true) => Handle::SW,
                (_, true, _, true) => Handle::SE,
                (true, _, _, _) if inside_y => Handle::W,
                (_, true, _, _) if inside_y => Handle::E,
                (_, _, true, _) if inside_x => Handle::N,
                (_, _, _, true) if inside_x => Handle::S,
                // ganzes Bild ausgewählt: im Inneren neuen Rahmen aufziehen
                _ if sr.contains(p) && !full => Handle::Move,
                _ => Handle::New,
            }
        };

        if let Some(p) = resp.hover_pos() {
            let icon = match crop.drag.map(|d| d.0).unwrap_or_else(|| hit(p)) {
                Handle::Move => egui::CursorIcon::Move,
                Handle::N | Handle::S => egui::CursorIcon::ResizeVertical,
                Handle::E | Handle::W => egui::CursorIcon::ResizeHorizontal,
                Handle::NE | Handle::SW => egui::CursorIcon::ResizeNeSw,
                Handle::NW | Handle::SE => egui::CursorIcon::ResizeNwSe,
                Handle::New => egui::CursorIcon::Crosshair,
            };
            ui.ctx().set_cursor_icon(icon);
        }
        if resp.drag_started()
            && let Some(p) = ui.ctx().input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
        {
            crop.drag = Some((hit(p), crop.r, to_norm(p)));
        }
        if resp.drag_stopped() {
            crop.drag = None;
        }
        if let (Some((handle, start, p0)), Some(p)) = (crop.drag, resp.interact_pointer_pos())
            && resp.dragged()
        {
            let p = to_norm(p);
            // Seitenverhältnis in normierten Koordinaten
            let an = crop.aspect.map(|a| a * ih / iw);
            let r = drag_rect(handle, start, p0, p, an);
            // gedreht: Rahmen darf nicht über das Bild hinaus (leere Ecken)
            let ok = !rotated || [r.left_top(), r.right_top(), r.left_bottom(), r.right_bottom()].iter().all(|c| ops::inside_rotated(c.x, c.y, angle, iw, ih));
            if ok {
                crop.r = r;
            }
        }

        // Abdunkeln außerhalb, Rahmen, Drittel-Linien, Griffe
        let shade = Color32::from_black_alpha(160);
        let sr = Rect::from_min_max(to_screen(crop.r.min), to_screen(crop.r.max));
        let outer = view;
        painter.rect_filled(Rect::from_min_max(outer.min, pos2(outer.max.x, sr.min.y)), 0.0, shade);
        painter.rect_filled(Rect::from_min_max(pos2(outer.min.x, sr.max.y), outer.max), 0.0, shade);
        painter.rect_filled(Rect::from_min_max(pos2(outer.min.x, sr.min.y), pos2(sr.min.x, sr.max.y)), 0.0, shade);
        painter.rect_filled(Rect::from_min_max(pos2(sr.max.x, sr.min.y), pos2(outer.max.x, sr.max.y)), 0.0, shade);
        let thin = Stroke::new(1.0, Color32::from_white_alpha(90));
        if rotated {
            // feines Raster zum Ausrichten
            let fine = Stroke::new(1.0, Color32::from_white_alpha(35));
            for k in 1..12 {
                let f = k as f32 / 12.0;
                painter.line_segment([pos2(sr.min.x + sr.width() * f, sr.min.y), pos2(sr.min.x + sr.width() * f, sr.max.y)], fine);
                painter.line_segment([pos2(sr.min.x, sr.min.y + sr.height() * f), pos2(sr.max.x, sr.min.y + sr.height() * f)], fine);
            }
        }
        for f in [1.0 / 3.0, 2.0 / 3.0] {
            let x = sr.min.x + sr.width() * f;
            let y = sr.min.y + sr.height() * f;
            painter.line_segment([pos2(x, sr.min.y), pos2(x, sr.max.y)], thin);
            painter.line_segment([pos2(sr.min.x, y), pos2(sr.max.x, y)], thin);
        }
        painter.rect_stroke(sr, 0.0, Stroke::new(1.5, Color32::WHITE), egui::StrokeKind::Middle);
        for c in [sr.left_top(), sr.right_top(), sr.left_bottom(), sr.right_bottom()] {
            painter.rect_filled(Rect::from_center_size(c, vec2(10.0, 10.0)), 1.0, Color32::WHITE);
        }
    }
}

/// Drehung (Grad), die die gezogene Linie `a`–`b` waagrecht bzw. – bei steilen Linien –
/// senkrecht macht; `None` für zu kurze Linien.
fn level_delta(a: Pos2, b: Pos2) -> Option<f32> {
    let d = b - a;
    if d.length() <= 12.0 {
        return None;
    }
    let mut phi = d.y.atan2(d.x).to_degrees();
    if phi > 90.0 {
        phi -= 180.0;
    } else if phi <= -90.0 {
        phi += 180.0;
    }
    Some(if phi.abs() <= 45.0 { -phi } else { phi.signum() * 90.0 - phi })
}

/// Zeichnet eine Textur um ihre Mitte gedreht (Grad, im Uhrzeigersinn).
pub fn paint_image_rotated(painter: &egui::Painter, tex: egui::TextureId, rect: Rect, angle: f32) {
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    if angle.abs() < 0.001 {
        painter.image(tex, rect, uv, Color32::WHITE);
        return;
    }
    let c = rect.center();
    let (s, co) = angle.to_radians().sin_cos();
    let mut mesh = egui::Mesh::with_texture(tex);
    mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
    for v in &mut mesh.vertices {
        let d = v.pos - c;
        v.pos = pos2(c.x + co * d.x - s * d.y, c.y + s * d.x + co * d.y);
    }
    painter.add(mesh);
}

fn drag_rect(handle: Handle, start: Rect, p0: Pos2, p: Pos2, an: Option<f32>) -> Rect {
    let unit = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    const MIN: f32 = 0.01;
    if handle == Handle::Move {
        let d = p - p0;
        let d = vec2(d.x.clamp(-start.min.x, 1.0 - start.max.x), d.y.clamp(-start.min.y, 1.0 - start.max.y));
        return start.translate(d);
    }
    // Ankerpunkt (gegenüberliegende Ecke/Kante) bestimmen
    let (anchor, handle) = match handle {
        Handle::New => (p0, Handle::SE),
        Handle::NW => (start.right_bottom(), handle),
        Handle::NE => (start.left_bottom(), handle),
        Handle::SW => (start.right_top(), handle),
        Handle::SE => (start.left_top(), handle),
        _ => (start.min, handle),
    };
    let Some(a) = an else {
        let mut r = start;
        match handle {
            Handle::New => r = Rect::from_two_pos(p0, p),
            Handle::N => r.min.y = p.y,
            Handle::S => r.max.y = p.y,
            Handle::W => r.min.x = p.x,
            Handle::E => r.max.x = p.x,
            _ => r = Rect::from_two_pos(anchor, p),
        }
        let r = Rect::from_two_pos(r.min, r.max).intersect(unit);
        return if r.width() < MIN || r.height() < MIN { start } else { r };
    };
    // mit festem Seitenverhältnis: Kanten wie die benachbarte Ecke behandeln
    let (anchor, sx, sy) = match handle {
        Handle::N | Handle::W => (start.right_bottom(), -1.0, -1.0),
        Handle::S | Handle::E => (start.left_top(), 1.0, 1.0),
        _ => {
            let d = p - anchor;
            (anchor, if d.x < 0.0 { -1.0 } else { 1.0 }, if d.y < 0.0 { -1.0 } else { 1.0 })
        }
    };
    let d = p - anchor;
    let mut w = d.x.abs().max(d.y.abs() * a);
    if matches!(handle, Handle::N | Handle::S) {
        w = d.y.abs() * a;
    } else if matches!(handle, Handle::E | Handle::W) {
        w = d.x.abs();
    }
    // Platz bis zum Bildrand
    let room_x = if sx > 0.0 { 1.0 - anchor.x } else { anchor.x };
    let room_y = if sy > 0.0 { 1.0 - anchor.y } else { anchor.y };
    w = w.min(room_x).min(room_y * a);
    let h = w / a;
    if w < MIN || h < MIN {
        return start;
    }
    let other = anchor + vec2(w * sx, h * sy);
    Rect::from_two_pos(anchor, other)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_drag_keeps_aspect_and_bounds() {
        let start = Rect::from_min_max(pos2(0.1, 0.1), pos2(0.5, 0.5));
        let r = drag_rect(Handle::SE, start, pos2(0.5, 0.5), pos2(2.0, 0.6), Some(1.0));
        assert!(r.max.x <= 1.0 && r.max.y <= 1.0);
        assert!((r.width() - r.height()).abs() < 1e-5);
        let m = drag_rect(Handle::Move, start, pos2(0.3, 0.3), pos2(0.9, 0.3), None);
        assert!((m.max.x - 1.0).abs() < 1e-5 && (m.width() - 0.4).abs() < 1e-5);
        let f = drag_rect(Handle::E, start, pos2(0.5, 0.3), pos2(0.8, 0.3), None);
        assert!((f.max.x - 0.8).abs() < 1e-5 && f.min == start.min);
    }

    #[test]
    fn level_line_makes_horizon_straight() {
        // leicht nach rechts unten geneigte Linie → gegen den Uhrzeigersinn drehen
        let d = level_delta(pos2(0.0, 0.0), pos2(100.0, 5.0)).unwrap();
        assert!((d + 2.862).abs() < 0.01, "{d}");
        // fast senkrechte Kante → senkrecht stellen
        let v = level_delta(pos2(0.0, 0.0), pos2(3.0, 100.0)).unwrap();
        assert!(v.abs() < 2.0 && v > 0.0, "{v}");
        assert!(level_delta(pos2(0.0, 0.0), pos2(5.0, 5.0)).is_none());
    }

    /// Ganzer Ablauf ohne Fenster: Zuschnitt rechnen, als Kopie speichern, Original bleibt.
    #[test]
    fn crop_and_save_copy() {
        let dir = std::env::temp_dir().join(format!("fotoedit_editor_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("bild.png");
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(40, 20, image::Rgb([10, 200, 10]))).save(&src).unwrap();
        let before = std::fs::read(&src).unwrap();
        let ctx = egui::Context::default();
        let mut ed = Editor::new();
        ed.start_crop();
        assert!(ed.cropping());
        ed.set_aspect(Some(1.0), [40, 20]);
        ed.apply_crop(&src, [40, 20]);
        assert!(!ed.cropping() && ed.busy() && ed.has_changes());
        let wait = |ed: &mut Editor| {
            for _ in 0..200 {
                let ev = ed.poll(&ctx);
                if !ev.is_empty() {
                    return ev;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("keine Rückmeldung");
        };
        assert!(matches!(wait(&mut ed)[0], Event::Edited));
        assert_eq!(ed.texture().map(|t| t.1), Some([20, 20]));
        ed.save(false).unwrap();
        let ev = wait(&mut ed);
        let Event::Saved { dest, overwritten } = &ev[0] else { panic!("nicht gespeichert") };
        assert!(!overwritten);
        assert_eq!(dest.file_name().unwrap(), "bild_bearbeitet.png");
        assert_eq!(image::image_dimensions(dest).unwrap(), (20, 20));
        assert_eq!(std::fs::read(&src).unwrap(), before);
        assert!(!ed.edited());

        // „Speichern unter“: nicht beschreibbares Format abgewiesen, Bearbeitung bleibt
        ed.rotate90(&src, 1);
        assert!(matches!(wait(&mut ed)[0], Event::Edited));
        assert!(ed.save_to(Target::As(dir.join("neu.heic"))).is_err());
        assert!(ed.edited());
        ed.save_to(Target::As(dir.join("neu.jpg"))).unwrap();
        let ev = wait(&mut ed);
        let Event::Saved { dest, overwritten } = &ev[0] else { panic!("nicht gespeichert") };
        assert!(!overwritten);
        assert_eq!(dest, &dir.join("neu.jpg"));
        assert_eq!(image::image_dimensions(dest).unwrap(), (20, 40));
        assert_eq!(std::fs::read(&src).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
