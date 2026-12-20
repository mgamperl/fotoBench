//! Fenster „Bild reparieren“ für fotoLib und fotoViewer.
//!
//! Ablauf: Mehrere Hintergrund-Threads suchen in allen Fotos die Bruchstellen ([`Source::analyze`]),
//! der Reihe nach, während man das erste schon ansieht; das nächste offene Foto wird vorab gerechnet;
//! das Fenster zeigt das reparierte Foto. Reiter **Standard**: die automatische Reparatur,
//! so weit sie geht. Reiter **Erweitert**: dieselben Bruchstellen von Hand nachstellen –
//! Versatz (Pfeiltasten), Beginn und Zeile des Bruchs, Farbstich (Regler oder „Farbe
//! angleichen“: erst oben, dann unten auf eine Stelle klicken, die gleich aussehen soll),
//! Bruchstellen hinzufügen und entfernen. Jede Änderung rechnet im Hintergrund neu.
//!
//! Reiter **Drehen & Zuschneiden**: das reparierte Foto drehen, gerade richten und zuschneiden
//! (mit dem Zuschnitt-Werkzeug aus [`crate::Editor`]), etwa um einen nicht ganz reparierbaren
//! Rand wegzuschneiden. Die Schritte gelten je Foto und werden beim Speichern nach der
//! Reparatur angewendet (dann neu kodiert). Daneben Sterne und Markierung (Pick, Abgelehnt,
//! zu löschen); die schreibt das Programm über [`RepairEvent::Labels`] sofort.
//!
//! Mehrere Fotos: Alle bekommen die Standard-Reparatur, man geht eines nach dem anderen durch
//! („Ersetzen und weiter“, „Als Kopie und weiter“, „Überspringen“); heile Fotos werden
//! übersprungen. Gespeichert wird über eigene Knöpfe über das Original (alte Fassung in den
//! Papierkorb) oder als Kopie `…_bearbeitet` (Enter: die zuletzt gewählte Art);
//! nacheinander in einem eigenen Thread. Das Programm bekommt jede gespeicherte Datei als
//! [`RepairEvent`] und lädt sie neu.

use std::path::PathBuf;
use std::sync::{mpsc, Arc};

use egui::{Color32, ColorImage, Key, Modifiers, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2};
use fotocore::theme::{font, space};
use fotocore::xmp::{Labels, Pick as Flag};
use fotocore::{tr, trn};
use image::{DynamicImage, RgbImage};

use crate::editor::{Colors, Editor};
use crate::ops::Op;
use crate::repair::Damage;
use crate::repair_source::{Source, Units};

/// Rückmeldung an das Programm.
pub enum RepairEvent {
    /// Datei gespeichert (`overwritten`: Original ersetzt). `backup` = Sicherung der alten
    /// Fassung für Rückgängig (siehe `fotocore::activity::Undo::FileEdited`).
    Saved { dest: PathBuf, overwritten: bool, backup: Option<PathBuf> },
    /// Sterne/Markierung von `path` geändert (nur mit [`RepairWindow::with_labels`]); das
    /// Programm schreibt sie wie seine eigene Bewertung.
    Labels { path: PathBuf, labels: Labels },
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Standard,
    Advanced,
    /// Drehen, gerade richten, zuschneiden
    Crop,
}

#[derive(Clone, PartialEq)]
enum State {
    /// Suche läuft noch
    Waiting,
    Ready,
    /// keine Bruchstelle gefunden
    Intact,
    Failed(String),
    Saving,
    Saved(PathBuf),
    Skipped,
}

struct Item {
    path: PathBuf,
    state: State,
    /// automatisch gefundene Bruchstellen
    standard: Vec<Damage>,
    /// aktuelle (ggf. von Hand geänderte) Bruchstellen
    breaks: Vec<Damage>,
    lossless: bool,
    band: u32,
    /// Drehen/Zuschneiden nach der Reparatur (mit Beschriftung)
    steps: Vec<(Op, String)>,
    /// Sterne und Markierung (`None`: das Programm bietet kein Bewerten an)
    labels: Option<Labels>,
}

/// Was ein Klick ins Bild gerade bewirkt.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    None,
    /// neue Bruchstelle an der angeklickten Stelle
    AddBreak,
    /// gewählte Bruchstelle an die angeklickte Stelle legen (Versatz und Farbe bleiben)
    MoveBreak,
    /// „Farbe angleichen“: erst die Stelle oberhalb …
    ColorAbove,
    /// … dann unterhalb (Farbe oben gemerkt)
    ColorBelow([f32; 3]),
}

/// Angezeigtes Foto.
struct View {
    idx: usize,
    source: Option<Arc<Source>>,
    loading: bool,
    tex: Option<TextureHandle>,
    before: Option<TextureHandle>,
    /// gezeigtes Ergebnis in voller Größe (für „Farbe angleichen“)
    shown: Option<Arc<RgbImage>>,
    /// Bruchstellen, für die `tex` gerechnet ist
    shown_breaks: Option<Vec<Damage>>,
    rendering: bool,
    before_requested: bool,
    error: Option<String>,
}

impl View {
    fn new(idx: usize) -> View {
        View { idx, source: None, loading: false, tex: None, before: None, shown: None, shown_breaks: None, rendering: false, before_requested: false, error: None }
    }
}

enum Msg {
    Analyzed(usize, Result<(Arc<Source>, Vec<Damage>), String>),
    Loaded(usize, Result<Arc<Source>, String>),
    /// `breaks` = `None`: Vorher-Bild
    Rendered { idx: usize, breaks: Option<Vec<Damage>>, result: Result<(ColorImage, Arc<RgbImage>), String> },
    Saved(usize, Result<(PathBuf, Option<PathBuf>), String>),
}

struct SaveJob {
    idx: usize,
    path: PathBuf,
    source: Option<Arc<Source>>,
    breaks: Vec<Damage>,
    lossless: bool,
    band: u32,
    steps: Vec<Op>,
    overwrite: bool,
}

pub struct RepairWindow {
    items: Vec<Item>,
    cur: usize,
    tab: Tab,
    overwrite: bool,
    view: View,
    /// im Hintergrund vorbereitetes nächstes Foto (mehrere Fotos)
    ahead: Option<View>,
    /// geladene Fotos aus der Suche, nur das angezeigte und die nächsten (Speicher)
    cache: std::collections::HashMap<usize, Arc<Source>>,
    sel: usize,
    pick: Pick,
    zoom: f32,
    pan: Vec2,
    show_before: bool,
    show_marks: bool,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    save_tx: mpsc::Sender<SaveJob>,
    events: Vec<RepairEvent>,
    ctx: egui::Context,
    open: bool,
    /// Drehen/Zuschneiden auf dem reparierten Foto
    editor: Editor,
    /// für dieses Foto und diese Bruchstellen ist `editor` vorbereitet
    editor_for: Option<(usize, Vec<Damage>)>,
}

const fn c(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

const SIDE: f32 = 300.0;

/// So viele Fotos ab dem angezeigten hält das Fenster aus der Suche geladen.
const AHEAD: usize = 3;

impl RepairWindow {
    /// Fenster für `files` öffnen; die Suche beginnt sofort im Hintergrund.
    pub fn open(ctx: &egui::Context, files: Vec<PathBuf>) -> RepairWindow {
        let (tx, rx) = mpsc::channel();
        let items: Vec<Item> = files
            .iter()
            .map(|p| Item { path: p.clone(), state: State::Waiting, standard: Vec::new(), breaks: Vec::new(), lossless: false, band: 8, steps: Vec::new(), labels: None })
            .collect();
        // Suche: mehrere Threads holen sich die Fotos der Reihe nach (das erste kommt so zuerst
        // dran, die übrigen laufen im Hintergrund, während man das erste ansieht). Wird das
        // Fenster geschlossen, enden sie nach dem Foto, an dem sie gerade sind.
        {
            let files = Arc::new(files.clone());
            let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4)).min(files.len());
            for _ in 0..threads {
                let (tx, ctx, files, next) = (tx.clone(), ctx.clone(), files.clone(), next.clone());
                std::thread::spawn(move || {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(p) = files.get(i) else { return };
                        let r = Source::analyze(p).map(|(s, f)| (Arc::new(s), f)).map_err(|e| format!("{e:#}"));
                        if tx.send(Msg::Analyzed(i, r)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                });
            }
        }
        // Speichern: nacheinander in einem Thread
        let (save_tx, save_rx) = mpsc::channel::<SaveJob>();
        {
            let (tx, ctx) = (tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                while let Ok(job) = save_rx.recv() {
                    let r = save_job(&job).map_err(|e| format!("{e:#}"));
                    if let Err(e) = &r {
                        log::warn!("Reparatur speichern ({}): {e}", job.path.display());
                    }
                    let _ = tx.send(Msg::Saved(job.idx, r));
                    ctx.request_repaint();
                }
            });
        }
        RepairWindow {
            items,
            cur: 0,
            tab: Tab::Standard,
            overwrite: true,
            view: View::new(0),
            ahead: None,
            cache: std::collections::HashMap::new(),
            sel: 0,
            pick: Pick::None,
            zoom: 1.0,
            pan: Vec2::ZERO,
            show_before: false,
            show_marks: true,
            tx,
            rx,
            save_tx,
            events: Vec::new(),
            ctx: ctx.clone(),
            open: true,
            editor: Editor::new(),
            editor_for: None,
        }
    }

    /// Sterne und Markierung der Fotos (gleiche Reihenfolge wie beim Öffnen): Das Fenster
    /// zeigt sie zum Ändern an und meldet Änderungen als [`RepairEvent::Labels`].
    pub fn with_labels(mut self, labels: Vec<Labels>) -> RepairWindow {
        for (item, l) in self.items.iter_mut().zip(labels) {
            item.labels = Some(l);
        }
        self
    }

    /// Nur für Screenshot-Hooks: Reiter „Erweitert“ zeigen.
    pub fn shot_advanced(&mut self) {
        self.tab = Tab::Advanced;
    }

    /// Nur für Screenshot-Hooks: Reiter „Drehen & Zuschneiden“ mit offenem Rahmen.
    pub fn shot_crop(&mut self) {
        self.tab = Tab::Crop;
    }

    /// Nur für Screenshot-Hooks: Zuschneiden beginnen (sobald das Bild bereit ist).
    pub fn shot_start_crop(&mut self) {
        self.editor.start_crop();
    }

    /// Ist das Fenster noch offen?
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Gespeicherte Dateien seit dem letzten Aufruf (zum Neuladen im Programm).
    pub fn take_events(&mut self) -> Vec<RepairEvent> {
        std::mem::take(&mut self.events)
    }

    fn multi(&self) -> bool {
        self.items.len() > 1
    }

    fn saving(&self) -> bool {
        self.items.iter().any(|i| i.state == State::Saving)
    }

    /// Nicht mehr offen: gespeichert, übersprungen, heil oder fehlerhaft.
    fn settled(s: &State) -> bool {
        matches!(s, State::Intact | State::Failed(_) | State::Saved(_) | State::Skipped)
    }

    /// Alle Fotos erledigt (Zusammenfassung zeigen)?
    fn finished(&self) -> bool {
        self.items.iter().all(|i| Self::settled(&i.state))
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Analyzed(i, r) => {
                    let Some(item) = self.items.get_mut(i) else { continue };
                    match r {
                        Ok((src, found)) => {
                            let u = src.units();
                            item.lossless = u.lossless;
                            item.band = u.band;
                            item.state = if found.is_empty() { State::Intact } else { State::Ready };
                            item.standard = found.clone();
                            item.breaks = found;
                            if let Some(v) = self.view_mut(i)
                                && v.source.is_none()
                            {
                                v.source = Some(src);
                                v.loading = false;
                            } else if i >= self.cur && i < self.cur + AHEAD {
                                self.cache.insert(i, src);
                            }
                        }
                        Err(e) => item.state = State::Failed(e),
                    }
                }
                Msg::Loaded(i, r) => {
                    let Some(v) = self.view_mut(i) else { continue };
                    v.loading = false;
                    match r {
                        Ok(s) => v.source = Some(s),
                        Err(e) => v.error = Some(e),
                    }
                }
                Msg::Rendered { idx, breaks, result } => {
                    let ctx = self.ctx.clone();
                    let current = self.items.get(idx).map(|i| i.breaks.clone());
                    let Some(v) = self.view_mut(idx) else { continue };
                    match (breaks, result) {
                        (None, Ok((img, _))) => v.before = Some(ctx.load_texture("fotoedit-repair-before", img, TextureOptions::LINEAR)),
                        (Some(b), Ok((img, rgb))) => {
                            v.rendering = false;
                            v.tex = Some(ctx.load_texture("fotoedit-repair", img, TextureOptions::LINEAR));
                            v.shown = Some(rgb);
                            v.shown_breaks = Some(b);
                        }
                        (b, Err(e)) => {
                            if b.is_some() {
                                v.rendering = false;
                                // nicht endlos neu versuchen
                                v.shown_breaks = current;
                            }
                            v.error = Some(e);
                        }
                    }
                }
                Msg::Saved(i, r) => {
                    let Some(item) = self.items.get_mut(i) else { continue };
                    match r {
                        Ok((dest, backup)) => {
                            item.state = State::Saved(dest.clone());
                            let overwritten = fotocore::library::path_under(&dest, &item.path) && fotocore::library::path_under(&item.path, &dest);
                            self.events.push(RepairEvent::Saved { dest, overwritten, backup });
                        }
                        Err(e) => item.state = State::Failed(e),
                    }
                }
            }
        }
    }

    /// Ansicht des Fotos `idx`: die angezeigte oder die vorbereitete nächste.
    fn view_mut(&mut self, idx: usize) -> Option<&mut View> {
        if self.view.idx == idx {
            return Some(&mut self.view);
        }
        self.ahead.as_mut().filter(|v| v.idx == idx)
    }

    /// Laden und Rechnen für das angezeigte Foto anstoßen; bei mehreren Fotos danach das
    /// nächste offene schon vorbereiten, damit der Wechsel ohne Warten geht.
    fn drive(&mut self) {
        Self::drive_view(&self.tx, &self.ctx, &self.items, &mut self.view);
        if !self.multi() || self.view.tex.is_none() || self.view.rendering {
            return;
        }
        let next = (self.cur + 1..self.items.len()).find(|&i| !Self::settled(&self.items[i].state) && self.items[i].state != State::Saving);
        let Some(next) = next else {
            self.ahead = None;
            return;
        };
        if self.ahead.as_ref().is_none_or(|v| v.idx != next) {
            let mut v = View::new(next);
            v.source = self.cache.get(&next).cloned();
            self.ahead = Some(v);
        }
        if let Some(v) = &mut self.ahead {
            Self::drive_view(&self.tx, &self.ctx, &self.items, v);
        }
    }

    fn drive_view(tx: &mpsc::Sender<Msg>, ctx: &egui::Context, items: &[Item], view: &mut View) {
        let idx = view.idx;
        let Some(item) = items.get(idx) else { return };
        if !matches!(item.state, State::Ready | State::Intact | State::Saving) {
            return;
        }
        let Some(src) = view.source.clone() else {
            if !view.loading {
                view.loading = true;
                let (tx, ctx, path, lossless, band) = (tx.clone(), ctx.clone(), item.path.clone(), item.lossless, item.band);
                std::thread::spawn(move || {
                    let r = Source::load(&path, lossless, band).map(Arc::new).map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Msg::Loaded(idx, r));
                    ctx.request_repaint();
                });
            }
            return;
        };
        if !view.before_requested {
            view.before_requested = true;
            spawn_render(tx, ctx, idx, src.clone(), None);
        }
        if !view.rendering && view.shown_breaks.as_ref() != Some(&item.breaks) {
            view.rendering = true;
            spawn_render(tx, ctx, idx, src, Some(item.breaks.clone()));
        }
    }

    /// Zum Foto `idx` wechseln.
    fn go_to(&mut self, idx: usize) {
        self.cur = idx;
        if self.view.idx != idx {
            // vorbereitet? Sonst neu, mit dem Foto aus der Suche, falls noch da
            self.view = match self.ahead.take() {
                Some(v) if v.idx == idx => v,
                other => {
                    self.ahead = other;
                    let mut v = View::new(idx);
                    v.source = self.cache.get(&idx).cloned();
                    v
                }
            };
            self.cache.retain(|&i, _| i > idx && i < idx + AHEAD);
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
            self.sel = 0;
            self.pick = Pick::None;
            self.editor.cancel_crop();
        }
    }

    /// Zum nächsten noch offenen Foto (ab `from`, sonst von vorn).
    fn next_open(&mut self, from: usize) {
        let n = self.items.len();
        if let Some(i) = (0..n).map(|k| (from + k) % n).find(|&i| !Self::settled(&self.items[i].state) && self.items[i].state != State::Saving) {
            self.go_to(i);
        }
    }

    /// Lässt sich das Foto `idx` speichern (etwas repariert oder bearbeitet, nichts rechnet)?
    fn can_save(&self, idx: usize) -> bool {
        let Some(i) = self.items.get(idx) else { return false };
        let editing = self.editor_for.as_ref().is_some_and(|(e, _)| *e == idx) && (self.editor.busy() || self.editor.cropping());
        i.state == State::Ready && (!i.breaks.is_empty() || !i.steps.is_empty()) && !editing
    }

    fn save_current(&mut self) {
        let idx = self.cur;
        let source = self.view_mut(idx).and_then(|v| v.source.clone());
        self.queue_save(idx, source);
    }

    fn queue_save(&mut self, idx: usize, source: Option<Arc<Source>>) {
        let Some(item) = self.items.get_mut(idx) else { return };
        if item.state != State::Ready {
            return;
        }
        if item.breaks.is_empty() && item.steps.is_empty() {
            return;
        }
        item.state = State::Saving;
        let steps = item.steps.iter().map(|(op, _)| *op).collect();
        let job = SaveJob { idx, path: item.path.clone(), source, breaks: item.breaks.clone(), lossless: item.lossless, band: item.band, steps, overwrite: self.overwrite };
        let _ = self.save_tx.send(job);
    }

    /// Pro Frame aufrufen, solange [`RepairWindow::is_open`].
    pub fn show(&mut self, ctx: &egui::Context, colors: Colors) {
        self.poll();
        // mehrere Fotos: ein heiles oder fehlerhaftes nicht anhalten, sondern weiter
        if self.multi() && Self::settled(&self.items[self.cur].state) && !self.finished() {
            let next = self.cur + 1;
            self.next_open(next);
        }
        self.drive();
        self.sync_editor(ctx);
        if self.view.rendering || self.view.loading || self.items.iter().any(|i| matches!(i.state, State::Waiting | State::Saving)) {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        let size = (ctx.content_rect().size() * 0.9).max(vec2(760.0, 520.0));
        fotocore::ui_kit::dialog_sized(ctx, "fotoedit-repair", size, |ui| {
            self.header(ui);
            ui.add_space(space::S);
            if self.multi() && self.finished() {
                self.summary(ui);
                return;
            }
            // Leiste des Zuschnitt-Werkzeugs (Seitenverhältnis, Drehen, Feinausrichten)
            if self.tab == Tab::Crop
                && self.editor.cropping()
                && let Some(size) = self.editor.texture().map(|(_, s)| s)
            {
                let path = self.items[self.cur].path.clone();
                let _ = self.editor.bar(ui, &path, size, colors);
                ui.add_space(space::XS);
            }
            let footer = 78.0;
            let main_h = (ui.available_height() - footer).max(200.0);
            ui.horizontal_top(|ui| {
                let img_w = (ui.available_width() - SIDE - space::M).max(200.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(img_w, main_h), Sense::click_and_drag());
                if self.tab == Tab::Crop {
                    self.crop_area(ui, rect, &resp, colors);
                } else {
                    self.image_area(ui, rect, &resp, colors);
                }
                ui.add_space(space::M);
                ui.vertical(|ui| {
                    ui.set_width(SIDE);
                    egui::ScrollArea::vertical().id_salt("fotoedit-repair-side").max_height(main_h).show(ui, |ui| {
                        self.rating_row(ui, colors);
                        match self.tab {
                            Tab::Standard => self.side_standard(ui),
                            Tab::Advanced => self.side_advanced(ui),
                            Tab::Crop => self.side_crop(ui),
                        }
                    });
                });
            });
            ui.add_space(space::S);
            self.footer(ui);
        });
        self.keys(ctx);
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Bild reparieren")).font(egui::FontId::proportional(font::TITLE)).strong());
            ui.add_space(space::L);
            if !(self.multi() && self.finished()) {
                ui.selectable_value(&mut self.tab, Tab::Standard, tr!("Standard")).on_hover_text(tr!("Automatische Reparatur, so weit sie geht"));
                ui.selectable_value(&mut self.tab, Tab::Advanced, tr!("Erweitert")).on_hover_text(tr!("Bruchstellen selbst nachstellen: Versatz, Lage und Farbe"));
                ui.selectable_value(&mut self.tab, Tab::Crop, tr!("Drehen & Zuschneiden"))
                    .on_hover_text(tr!("Das reparierte Foto drehen, gerade richten oder zuschneiden – etwa einen Rand, der sich nicht reparieren ließ"));
            }
        });
        let item = &self.items[self.cur];
        let name = item.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let line = if self.multi() { tr!("Foto {i} von {n}: {name}", i = self.cur + 1, n = self.items.len(), name) } else { name.into() };
        ui.label(RichText::new(line).color(c(fotocore::theme::color::TEXT_MUTED)));
    }

    /// Bildpixel → Bildschirm und zurück für die aktuelle Anzeige.
    fn image_rect(&self, area: Rect, size: [f32; 2]) -> Rect {
        let fit = (area.width() / size[0]).min(area.height() / size[1]).max(1e-4) * self.zoom;
        Rect::from_center_size(area.center() + self.pan, vec2(size[0] * fit, size[1] * fit))
    }

    fn image_area(&mut self, ui: &mut egui::Ui, area: Rect, resp: &egui::Response, colors: Colors) {
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 4.0, c(fotocore::theme::color::IMAGE_BG));
        let item = &self.items[self.cur];
        let msg = match &item.state {
            State::Waiting => Some(tr!("Suche Bruchstellen …").to_string()),
            State::Failed(e) => Some(tr!("Fehler: {e}", e).to_string()),
            _ => None,
        };
        let tex = if self.show_before { self.view.before.as_ref().or(self.view.tex.as_ref()) } else { self.view.tex.as_ref() };
        let units = self.view.source.as_ref().map(|s| s.units());
        let (Some(tex), Some(units)) = (tex, units) else {
            let text = msg.or_else(|| self.view.error.clone()).unwrap_or_else(|| tr!("lädt …").to_string());
            painter.text(area.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(font::HEADING), c(fotocore::theme::color::TEXT_MUTED));
            if self.view.error.is_none() && !matches!(item.state, State::Failed(_)) {
                egui::Spinner::new().size(28.0).paint_at(ui, Rect::from_center_size(area.center() + vec2(0.0, 36.0), Vec2::splat(28.0)));
            }
            return;
        };
        // Bildgröße in Pixeln (Textur kann verkleinert sein)
        let size = [(units.size.0 * units.scale) as f32, (units.size.1 * units.scale) as f32];
        let size = match &self.view.shown {
            Some(img) => [img.width() as f32, img.height() as f32],
            None => size,
        };
        // Zoom mit dem Mausrad um den Mauszeiger, Ziehen verschiebt, Doppelklick passt ein
        if let Some(hover) = resp.hover_pos() {
            let (wheel, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (wheel / 300.0).exp();
            if (factor - 1.0).abs() > 1e-4 {
                let old = self.zoom;
                self.zoom = (self.zoom * factor).clamp(1.0, 40.0);
                let f = self.zoom / old;
                let center = area.center() + self.pan;
                self.pan += (hover - center) * (1.0 - f);
            }
        }
        if resp.dragged() && self.pick == Pick::None {
            self.pan += resp.drag_delta();
        }
        if resp.double_clicked() {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
        }
        if self.zoom <= 1.0 {
            self.pan = Vec2::ZERO;
        }
        let img_rect = self.image_rect(area, size);
        painter.image(tex.id(), img_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        let to_screen = |x: f32, y: f32| pos2(img_rect.min.x + x / size[0] * img_rect.width(), img_rect.min.y + y / size[1] * img_rect.height());
        // Bruchstellen markieren: Treppe am Beginn des Bruchs. Maustaste im Bild gedrückt
        // halten blendet sie aus, um zu sehen, ob die Naht passt (nicht beim Setzen per Klick).
        let held = resp.is_pointer_button_down_on() && self.pick == Pick::None;
        if self.show_marks && !self.show_before && !held {
            let s = units.scale as f32;
            for (i, d) in self.items[self.cur].breaks.iter().enumerate() {
                let (y, y2, x0) = (d.row as f32 * s, (d.row + d.band.max(1)) as f32 * s, d.col as f32 * s);
                let selected = self.tab == Tab::Advanced && i == self.sel;
                let stroke = Stroke::new(if selected { 2.5 } else { 1.5 }, if selected { colors.line } else { colors.accent.gamma_multiply(0.8) });
                painter.line_segment([to_screen(x0, y), to_screen(size[0], y)], stroke);
                painter.line_segment([to_screen(x0, y), to_screen(x0, y2)], stroke);
                painter.line_segment([to_screen(0.0, y2), to_screen(x0, y2)], stroke);
                painter.text(to_screen(0.0, y) + vec2(4.0, -2.0), egui::Align2::LEFT_BOTTOM, format!("{}", i + 1), egui::FontId::proportional(font::SMALL), stroke.color);
            }
        }
        if self.view.rendering {
            egui::Spinner::new().size(22.0).paint_at(ui, Rect::from_min_size(area.right_top() + vec2(-32.0, 10.0), Vec2::splat(22.0)));
        }
        // Klick ins Bild: Bruch hinzufügen bzw. Farbe angleichen
        if self.pick != Pick::None {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
            && img_rect.contains(p)
        {
            let x = (p.x - img_rect.min.x) / img_rect.width() * size[0];
            let y = (p.y - img_rect.min.y) / img_rect.height() * size[1];
            self.click_image(units, x, y);
        }
    }

    fn click_image(&mut self, units: Units, x: f32, y: f32) {
        match self.pick {
            Pick::None => {}
            Pick::AddBreak => {
                let d = units.damage_at(x, y);
                let breaks = &mut self.items[self.cur].breaks;
                breaks.push(d);
                self.sel = breaks.len() - 1;
                self.pick = Pick::None;
            }
            Pick::MoveBreak => {
                let at = units.damage_at(x, y);
                if let Some(d) = self.items[self.cur].breaks.get_mut(self.sel) {
                    d.row = at.row;
                    d.col = at.col;
                }
                self.pick = Pick::None;
            }
            Pick::ColorAbove => {
                if let Some(rgb) = self.sample(x, y) {
                    self.pick = Pick::ColorBelow(rgb);
                }
            }
            Pick::ColorBelow(above) => {
                if let Some(below) = self.sample(x, y)
                    && let Some(d) = self.items[self.cur].breaks.get_mut(self.sel)
                {
                    let delta = units.color_delta([below[0] - above[0], below[1] - above[1], below[2] - above[2]]);
                    for (o, dv) in d.offset.iter_mut().zip(delta) {
                        *o += dv;
                    }
                }
                self.pick = Pick::None;
            }
        }
    }

    /// Mittlere Farbe um `(x, y)` im gezeigten Ergebnis (5×5 Pixel).
    fn sample(&self, x: f32, y: f32) -> Option<[f32; 3]> {
        let img = self.view.shown.as_ref()?;
        let (w, h) = (img.width() as i64, img.height() as i64);
        let (cx, cy) = (x as i64, y as i64);
        let mut sum = [0f32; 3];
        let mut n = 0.0;
        for yy in (cy - 2).max(0)..=(cy + 2).min(h - 1) {
            for xx in (cx - 2).max(0)..=(cx + 2).min(w - 1) {
                let p = img.get_pixel(xx as u32, yy as u32).0;
                for k in 0..3 {
                    sum[k] += p[k] as f32;
                }
                n += 1.0;
            }
        }
        (n > 0.0).then(|| sum.map(|v| v / n))
    }

    fn side_standard(&mut self, ui: &mut egui::Ui) {
        let muted = c(fotocore::theme::color::TEXT_MUTED);
        let item = &self.items[self.cur];
        match &item.state {
            State::Waiting => {
                ui.label(tr!("Suche Bruchstellen …"));
            }
            State::Intact => {
                ui.label(tr!("Keine beschädigte Stelle gefunden – das Foto sieht heil aus."));
                ui.label(RichText::new(tr!("Ist doch etwas verrutscht, kannst du unter „Erweitert“ selbst eine Bruchstelle setzen.")).color(muted));
            }
            State::Failed(e) => {
                ui.label(RichText::new(tr!("Fehler: {e}", e)).color(c(fotocore::theme::signal::REJECT)));
            }
            State::Saved(p) => {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                ui.label(tr!("Gespeichert als {name}", name));
            }
            State::Skipped => {
                ui.label(tr!("Übersprungen"));
            }
            State::Ready | State::Saving if item.standard.is_empty() && item.breaks.is_empty() => {
                ui.label(tr!("Keine beschädigte Stelle gefunden – das Foto sieht heil aus."));
                if !item.steps.is_empty() {
                    ui.label(RichText::new(tr!("Gedreht bzw. zugeschnitten – „Speichern“ übernimmt es.")).color(muted));
                }
            }
            State::Ready | State::Saving => {
                let n = item.standard.len();
                ui.label(RichText::new(trn!(n, "{n} Bruchstelle gefunden und behoben", "{n} Bruchstellen gefunden und behoben")).strong());
                ui.label(RichText::new(if item.lossless {
                    tr!("Verlustfrei in den JPEG-Daten: nichts wird neu komprimiert, EXIF bleibt erhalten.")
                } else {
                    tr!("Auf den Pixeln repariert (kein unbeschädigtes Baseline-JPEG).")
                })
                .color(muted));
                if item.breaks != item.standard {
                    ui.add_space(space::S);
                    ui.label(RichText::new(tr!("Von Hand angepasst.")).color(c(fotocore::theme::signal::WARNING)));
                    if ui.button(tr!("Standard wiederherstellen")).clicked() {
                        let item = &mut self.items[self.cur];
                        item.breaks = item.standard.clone();
                    }
                }
                ui.add_space(space::S);
                ui.label(RichText::new(tr!("Stimmt etwas noch nicht, im Reiter „Erweitert“ nachstellen.")).color(muted));
            }
        }
        self.view_options(ui);
    }

    fn view_options(&mut self, ui: &mut egui::Ui) {
        let muted = c(fotocore::theme::color::TEXT_MUTED);
        ui.add_space(space::M);
        ui.separator();
        ui.checkbox(&mut self.show_before, tr!("Vorher zeigen")).on_hover_text(tr!("Das Foto ohne Reparatur zeigen (Taste V)"));
        ui.checkbox(&mut self.show_marks, tr!("Bruchstellen markieren"));
        ui.label(RichText::new(tr!("Mausrad zoomt, Ziehen verschiebt, Doppelklick passt ein. Maustaste im Bild gedrückt halten blendet die Markierungen aus.")).color(muted));
        if self.view.source.as_ref().is_some_and(|s| s.units().turned) {
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Das Foto wird hier so gezeigt, wie die Bilddaten gespeichert sind (Hochformat liegt quer); gespeichert wird es wieder richtig gedreht.")).color(muted));
        }
    }

    fn side_advanced(&mut self, ui: &mut egui::Ui) {
        let muted = c(fotocore::theme::color::TEXT_MUTED);
        let Some(units) = self.view.source.as_ref().map(|s| s.units()) else {
            ui.label(tr!("lädt …"));
            return;
        };
        if !matches!(self.items[self.cur].state, State::Ready | State::Intact) {
            self.side_standard(ui);
            return;
        }
        // Heiles Foto, aber der Nutzer setzt eine Bruchstelle: dann ist es reparierbar
        if self.items[self.cur].state == State::Intact && !self.items[self.cur].breaks.is_empty() {
            self.items[self.cur].state = State::Ready;
        }
        let n = self.items[self.cur].breaks.len();
        self.sel = self.sel.min(n.saturating_sub(1));
        ui.label(RichText::new(tr!("Bruchstellen")).strong());
        for i in 0..n {
            let row = self.items[self.cur].breaks[i].row * units.scale;
            if ui.selectable_label(self.sel == i, tr!("Bruch {i}: Zeile {row}", i = i + 1, row)).clicked() {
                self.sel = i;
            }
        }
        ui.horizontal(|ui| {
            let adding = self.pick == Pick::AddBreak;
            if ui.selectable_label(adding, tr!("+ Hinzufügen")).on_hover_text(tr!("Danach im Bild auf den Beginn der kaputten Stelle klicken")).clicked() {
                self.pick = if adding { Pick::None } else { Pick::AddBreak };
            }
            let moving = self.pick == Pick::MoveBreak;
            if ui
                .add_enabled(n > 0, egui::Button::selectable(moving, tr!("Neu setzen")))
                .on_hover_text(tr!("Danach im Bild auf die richtige Stelle für den gewählten Bruch klicken; Versatz und Farbe bleiben"))
                .clicked()
            {
                self.pick = if moving { Pick::None } else { Pick::MoveBreak };
            }
            if ui.add_enabled(n > 0, egui::Button::new(tr!("Entfernen"))).clicked() {
                self.items[self.cur].breaks.remove(self.sel);
                self.sel = self.sel.saturating_sub(1);
            }
        });
        if matches!(self.pick, Pick::AddBreak | Pick::MoveBreak) {
            ui.label(RichText::new(tr!("Klicke im Bild auf die Stelle, ab der das Bild verrutscht ist.")).color(c(fotocore::theme::signal::INFO)));
        }
        // nach „Entfernen“ neu zählen (sonst Zugriff auf eine entfernte Bruchstelle)
        let n = self.items[self.cur].breaks.len();
        self.sel = self.sel.min(n.saturating_sub(1));
        if n == 0 {
            self.view_options(ui);
            return;
        }
        ui.add_space(space::M);
        ui.separator();
        let step = units.step as i32;
        let px = units.scale as i32;
        let lossless = units.lossless;
        let (w, h) = units.size;
        let mut color_pick = None;
        let d = &mut self.items[self.cur].breaks[self.sel];
        egui::Grid::new(egui::Id::unique("fotoedit-repair-grid")).num_columns(2).spacing([space::S, space::S]).show(ui, |ui| {
            ui.label(tr!("Versatz")).on_hover_text(tr!("Wie weit der Rest des Bildes zurückgeschoben wird. Pfeiltasten ← →, mit Umschalt in großen Schritten."));
            // Werte in Bildpixeln anzeigen und eintippen, intern im Raster der Bruchstellen
            let mut v = d.shift * px;
            if stepper(ui, &mut v, -(w as i32) * px..=(w as i32) * px, step * px, ["◀", "▶"]) {
                d.shift = (v / px / step) * step;
            }
            ui.end_row();
            ui.label(tr!("Beginn")).on_hover_text(tr!("Spalte, ab der die Zeile kaputt ist"));
            let mut v = (d.col as i32) * px;
            if stepper(ui, &mut v, 0..=(w.saturating_sub(1) as i32) * px, step * px, ["◀", "▶"]) {
                d.col = ((v / px / step) * step).max(0) as u32;
            }
            ui.end_row();
            ui.label(tr!("Zeile")).on_hover_text(tr!("Bildzeile, an der der Bruch liegt (Pfeiltasten ↑ ↓)"));
            let band = d.band.max(1) as i32;
            let mut v = (d.row as i32) * px;
            if stepper(ui, &mut v, 0..=(h.saturating_sub(1) as i32) * px, band * px, ["▲", "▼"]) {
                d.row = ((v / px / band) * band).max(0) as u32;
            }
            ui.end_row();
            let names = if lossless { [tr!("Helligkeit"), tr!("Blau–Gelb"), tr!("Rot–Grün")] } else { [tr!("Rot"), tr!("Grün"), tr!("Blau")] };
            for (k, name) in names.into_iter().enumerate() {
                ui.label(name).on_hover_text(tr!("Farbstich, der unterhalb des Bruchs abgezogen wird"));
                ui.add(egui::DragValue::new(&mut d.offset[k]).range(-crate::repair::MAX_OFFSET..=crate::repair::MAX_OFFSET).speed(0.5));
                ui.end_row();
            }
        });
        ui.add_space(space::S);
        let picking = matches!(self.pick, Pick::ColorAbove | Pick::ColorBelow(_));
        if ui
            .selectable_label(picking, tr!("Farbe angleichen …"))
            .on_hover_text(tr!("Erst oberhalb, dann unterhalb des Bruchs auf eine Stelle klicken, die gleich aussehen soll"))
            .clicked()
        {
            color_pick = Some(!picking);
        }
        match self.pick {
            Pick::ColorAbove => {
                ui.label(RichText::new(tr!("Klicke oberhalb des Bruchs auf eine Stelle mit der richtigen Farbe.")).color(c(fotocore::theme::signal::INFO)));
            }
            Pick::ColorBelow(_) => {
                ui.label(RichText::new(tr!("Jetzt unterhalb des Bruchs auf eine Stelle klicken, die genauso aussehen soll.")).color(c(fotocore::theme::signal::INFO)));
            }
            _ => {}
        }
        if let Some(on) = color_pick {
            self.pick = if on { Pick::ColorAbove } else { Pick::None };
        }
        ui.add_space(space::S);
        if ui.button(tr!("Alles auf Standard zurücksetzen")).clicked() {
            let item = &mut self.items[self.cur];
            item.breaks = item.standard.clone();
            self.sel = 0;
        }
        ui.label(RichText::new(tr!("Die Bruchstellen werden von oben nach Nummer behoben; eine spätere bezieht sich auf das Bild nach den früheren.")).color(muted));
        self.view_options(ui);
    }

    /// Zuschnitt-Werkzeug mit dem angezeigten Foto abgleichen: fertige Schritte ins Foto
    /// übernehmen; im Reiter „Drehen & Zuschneiden“ mit dem reparierten Bild vorbereiten
    /// (neu, wenn sich Foto oder Bruchstellen geändert haben – die Schritte bleiben).
    fn sync_editor(&mut self, ctx: &egui::Context) {
        for ev in self.editor.poll(ctx) {
            if let crate::Event::Error(e) = ev {
                self.view.error = Some(e);
            }
        }
        let idx = self.view.idx;
        let Some(item) = self.items.get(idx) else { return };
        let current = self.editor_for.as_ref().is_some_and(|(i, b)| *i == idx && *b == item.breaks);
        if current {
            if !self.editor.busy() {
                let item = &mut self.items[idx];
                item.steps = self.editor.steps();
                // heiles Foto, aber gedreht/zugeschnitten: dann lässt es sich speichern
                if item.state == State::Intact && !item.steps.is_empty() {
                    item.state = State::Ready;
                }
            }
            return;
        }
        if self.tab != Tab::Crop || self.editor.busy() || self.view.shown_breaks.as_ref() != Some(&item.breaks) {
            return;
        }
        let (Some(img), Some(src)) = (self.view.shown.clone(), self.view.source.clone()) else { return };
        let image = src.oriented(DynamicImage::ImageRgb8((*img).clone()));
        self.editor.start_from(&item.path, image, item.steps.clone());
        self.editor_for = Some((idx, item.breaks.clone()));
    }

    /// Bildfläche im Reiter „Drehen & Zuschneiden“: das bearbeitete Foto, beim Zuschneiden
    /// mit Rahmen bzw. Horizont-Linie.
    fn crop_area(&mut self, ui: &mut egui::Ui, area: Rect, resp: &egui::Response, colors: Colors) {
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 4.0, c(fotocore::theme::color::IMAGE_BG));
        let ready = self.editor_for.as_ref().is_some_and(|(i, _)| *i == self.view.idx);
        let Some((tex, size)) = self.editor.texture().filter(|_| ready).map(|(t, s)| (t.id(), s)) else {
            let text = self.view.error.clone().unwrap_or_else(|| tr!("lädt …").to_string());
            painter.text(area.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(font::HEADING), c(fotocore::theme::color::TEXT_MUTED));
            if self.view.error.is_none() {
                egui::Spinner::new().size(28.0).paint_at(ui, Rect::from_center_size(area.center() + vec2(0.0, 36.0), Vec2::splat(28.0)));
            }
            return;
        };
        // etwas Rand, damit die Griffe des Rahmens greifbar bleiben
        let inner = area.shrink(space::L);
        let fit = (inner.width() / size[0] as f32).min(inner.height() / size[1] as f32).max(1e-4);
        let img_rect = Rect::from_center_size(area.center(), vec2(size[0] as f32 * fit, size[1] as f32 * fit));
        crate::editor::paint_image_rotated(&painter, tex, img_rect, self.editor.angle());
        if self.editor.cropping() {
            self.editor.overlay(ui, resp, img_rect, size, colors);
        }
        if self.editor.busy() {
            egui::Spinner::new().size(22.0).paint_at(ui, Rect::from_min_size(area.right_top() + vec2(-32.0, 10.0), Vec2::splat(22.0)));
        }
    }

    fn side_crop(&mut self, ui: &mut egui::Ui) {
        let muted = c(fotocore::theme::color::TEXT_MUTED);
        if !matches!(self.items[self.cur].state, State::Ready | State::Intact) {
            self.side_standard(ui);
            return;
        }
        let path = self.items[self.cur].path.clone();
        let ready = self.editor_for.as_ref().is_some_and(|(i, _)| *i == self.cur) && !self.editor.busy();
        let cropping = self.editor.cropping();
        ui.label(RichText::new(tr!("Wirkt auf das reparierte Foto. Ließ sich ein Teil nicht reparieren, kannst du ihn hier wegschneiden.")).color(muted));
        ui.add_space(space::S);
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(ready, egui::Button::new(tr!("90° links"))).on_hover_text(tr!("Links drehen ( [ )")).clicked() {
                self.editor.rotate90(&path, 3);
            }
            if ui.add_enabled(ready, egui::Button::new(tr!("90° rechts"))).on_hover_text(tr!("Rechts drehen ( ] )")).clicked() {
                self.editor.rotate90(&path, 1);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(ready && !cropping, egui::Button::new(tr!("Zuschneiden …")))
                .on_hover_text(tr!("Rahmen im Bild ziehen; Enter übernimmt, Esc bricht ab (C)"))
                .clicked()
            {
                self.editor.start_crop();
            }
            if ui
                .add_enabled(ready && !cropping, egui::Button::new(tr!("Gerade richten …")))
                .on_hover_text(tr!("Linie entlang des Horizonts ziehen – das Bild wird danach gerade gerichtet"))
                .clicked()
            {
                self.editor.start_leveling();
            }
        });
        if cropping {
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Rahmen im Bild ziehen, oben Seitenverhältnis und Feinausrichtung wählen. „Übernehmen“ (Enter) schneidet zu.")).color(c(fotocore::theme::signal::INFO)));
        }
        let steps = &self.items[self.cur].steps;
        if !steps.is_empty() {
            ui.add_space(space::S);
            let list = steps.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join(", ");
            ui.label(RichText::new(tr!("Bearbeitet: {list}", list)).strong());
            ui.label(RichText::new(tr!("Beim Speichern wird das Foto neu kodiert; EXIF-Daten bleiben erhalten.")).color(muted));
            if ui.add_enabled(ready && !cropping, egui::Button::new(tr!("Drehen und Zuschneiden zurücksetzen"))).clicked() {
                self.items[self.cur].steps.clear();
                self.editor_for = None;
                self.editor.discard();
            }
        }
    }

    /// Sterne und Markierung des angezeigten Fotos (nur, wenn das Programm sie mitgibt).
    fn rating_row(&mut self, ui: &mut egui::Ui, colors: Colors) {
        let Some(l) = self.items[self.cur].labels else { return };
        let mut change: Option<Labels> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for n in 1..=5u8 {
                let on = n <= l.rating;
                let star = RichText::new("★").size(font::HEADING).color(if on { colors.line } else { c(fotocore::theme::color::TEXT_MUTED) });
                let r = ui.add(egui::Button::new(star).frame(false)).on_hover_text(tr!("Sterne vergeben (Tasten 0–5) – nochmal auf denselben Stern: keine"));
                if r.clicked() {
                    change = Some(Labels { rating: if l.rating == n { 0 } else { n }, ..l });
                }
            }
            ui.add_space(space::S);
            let flag = |ui: &mut egui::Ui, on: bool, text: &str, tip: &str| ui.add(egui::Button::selectable(on, text)).on_hover_text(tip).clicked();
            if flag(ui, l.pick == Flag::Accepted, tr!("Pick"), tr!("Pick (P)")) {
                change = Some(Labels { pick: if l.pick == Flag::Accepted { Flag::None } else { Flag::Accepted }, ..l });
            }
            if flag(ui, l.pick == Flag::Rejected, tr!("Ablehnen"), tr!("Ablehnen (X)")) {
                change = Some(Labels { pick: if l.pick == Flag::Rejected { Flag::None } else { Flag::Rejected }, ..l });
            }
            if flag(ui, l.to_delete, tr!("zu löschen"), tr!("Zum Löschen vormerken (D) – gelöscht wird erst in der Galerie, in den Papierkorb")) {
                change = Some(Labels { to_delete: !l.to_delete, ..l });
            }
        });
        if let Some(new) = change {
            self.set_labels(new);
        }
        ui.add_space(space::S);
        ui.separator();
    }

    /// Tasten zum Bewerten wie in fotoLib und fotoViewer: 0–5, P, X, U, D.
    fn rating_keys(&mut self, ctx: &egui::Context) {
        let Some(l) = self.items[self.cur].labels else { return };
        let k = |key: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        let mut new = l;
        for (n, key) in [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5].into_iter().enumerate() {
            if k(key) {
                new.rating = n as u8;
            }
        }
        if k(Key::P) {
            new.pick = if l.pick == Flag::Accepted { Flag::None } else { Flag::Accepted };
        }
        if k(Key::X) {
            new.pick = if l.pick == Flag::Rejected { Flag::None } else { Flag::Rejected };
        }
        if k(Key::U) {
            new.pick = Flag::None;
            new.to_delete = false;
        }
        if k(Key::D) {
            new.to_delete = !l.to_delete;
        }
        self.set_labels(new);
    }

    /// Neue Sterne/Markierung für das angezeigte Foto (an Reject gekoppelt wie überall).
    fn set_labels(&mut self, new: Labels) {
        let item = &mut self.items[self.cur];
        let Some(before) = item.labels else { return };
        let new = Labels::coupled(before, new);
        if new == before {
            return;
        }
        item.labels = Some(new);
        self.events.push(RepairEvent::Labels { path: item.path.clone(), labels: new });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let ready = self.can_save(self.cur);
        let item = &self.items[self.cur];
        let writable = crate::ops::can_overwrite(&item.path);
        if !writable {
            ui.label(RichText::new(tr!("Dieses Format lässt sich nicht überschreiben – nur als Kopie speichern.")).color(c(fotocore::theme::signal::WARNING)));
        } else if crate::ops::overwrite_is_permanent(&item.path) {
            ui.label(RichText::new(tr!("Achtung: Das Laufwerk hat keinen Papierkorb – beim Ersetzen geht die alte Fassung endgültig verloren.")).color(c(fotocore::theme::signal::REJECT)));
        }
        // Speichern als eigene Knöpfe: Original ersetzen oder Kopie; Enter nimmt die zuletzt
        // gewählte Art (anfangs „ersetzen“)
        let multi = self.multi();
        let enter_replace = self.overwrite && writable;
        let mut save: Option<bool> = None;
        ui.horizontal(|ui| {
            let replace_text = if multi { tr!("Ersetzen und weiter") } else { tr!("Original ersetzen") };
            let copy_text = if multi { tr!("Als Kopie und weiter") } else { tr!("Als Kopie speichern") };
            let replace_tip = if !writable {
                tr!("Dieses Format lässt sich nicht überschreiben").to_string()
            } else if enter_replace {
                tr!("Die alte Fassung kommt in den Papierkorb (Enter)").to_string()
            } else {
                tr!("Die alte Fassung kommt in den Papierkorb").to_string()
            };
            let copy_tip = if enter_replace { tr!("Neue Datei …_bearbeitet, das Original bleibt").to_string() } else { tr!("Neue Datei …_bearbeitet, das Original bleibt (Enter)").to_string() };
            if multi && ui.add_enabled(self.cur > 0, egui::Button::new(tr!("◀ Zurück"))).clicked() {
                let prev = (0..self.cur).rev().find(|&i| matches!(self.items[i].state, State::Ready | State::Skipped | State::Waiting));
                if let Some(p) = prev {
                    if matches!(self.items[p].state, State::Skipped) {
                        self.items[p].state = State::Ready;
                    }
                    self.go_to(p);
                }
            }
            let strong = |t: &str, on: bool| if on { RichText::new(t).strong() } else { RichText::new(t) };
            if ui.add_enabled(ready && writable, egui::Button::new(strong(replace_text, enter_replace))).on_hover_text(replace_tip).on_disabled_hover_text(tr!("Dieses Format lässt sich nicht überschreiben")).clicked() {
                save = Some(true);
            }
            if ui.add_enabled(ready, egui::Button::new(strong(copy_text, !enter_replace))).on_hover_text(copy_tip).clicked() {
                save = Some(false);
            }
            if self.multi() {
                if ui.add_enabled(!Self::settled(&self.items[self.cur].state), egui::Button::new(tr!("Überspringen"))).clicked() {
                    self.items[self.cur].state = State::Skipped;
                    let next = self.cur + 1;
                    self.next_open(next);
                }
                let analyzing = self.items.iter().any(|i| i.state == State::Waiting);
                let rest = self.items.iter().filter(|i| i.state == State::Ready).count();
                let mut all: Option<bool> = None;
                ui.add_enabled_ui(!analyzing && rest > 0, |ui| {
                    ui.menu_button(tr!("Alle übrigen speichern ({n}) …", n = rest), |ui| {
                        if ui.button(tr!("Originale ersetzen")).on_hover_text(tr!("Alte Fassungen in den Papierkorb; Formate, die sich nicht überschreiben lassen, als Kopie")).clicked() {
                            all = Some(true);
                            ui.close();
                        }
                        if ui.button(tr!("Als Kopien speichern")).on_hover_text(tr!("Neue Dateien …_bearbeitet, die Originale bleiben")).clicked() {
                            all = Some(false);
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text(if analyzing { tr!("Die Suche läuft noch") } else { tr!("Alle noch offenen Fotos so speichern, wie sie gerade eingestellt sind (sonst Standard)") });
                });
                if let Some(overwrite) = all {
                    self.overwrite = overwrite;
                    for i in 0..self.items.len() {
                        let src = self.view_mut(i).and_then(|v| v.source.clone()).or_else(|| self.cache.get(&i).cloned());
                        self.queue_save(i, src);
                    }
                }
            }
            let saving = self.saving();
            let close_text = if saving { tr!("Speichert …") } else { tr!("Schließen") };
            if ui.add_enabled(!saving, egui::Button::new(close_text)).clicked() {
                self.open = false;
            }
        });
        if let Some(overwrite) = save {
            self.overwrite = overwrite;
            self.save_current();
            if multi {
                let next = self.cur + 1;
                self.next_open(next);
            }
        }
        // ein einzelnes Foto: nach dem Speichern schließen
        if !self.multi() && matches!(self.items[0].state, State::Saved(_)) {
            self.open = false;
        }
    }

    fn summary(&mut self, ui: &mut egui::Ui) {
        let count = |f: &dyn Fn(&State) -> bool| self.items.iter().filter(|i| f(&i.state)).count();
        let saved = count(&|s| matches!(s, State::Saved(_)));
        let skipped = count(&|s| *s == State::Skipped);
        let intact = count(&|s| *s == State::Intact);
        ui.label(RichText::new(tr!("Fertig.")).strong());
        ui.label(trn!(saved, "{n} Foto repariert und gespeichert.", "{n} Fotos repariert und gespeichert."));
        if intact > 0 {
            ui.label(trn!(intact, "{n} Foto ist heil und blieb unverändert.", "{n} Fotos sind heil und blieben unverändert."));
        }
        if skipped > 0 {
            ui.label(trn!(skipped, "{n} Foto übersprungen.", "{n} Fotos übersprungen."));
        }
        let errors: Vec<(fotocore::ui_kit::Status, String)> = self
            .items
            .iter()
            .filter_map(|i| match &i.state {
                State::Failed(e) => Some((fotocore::ui_kit::Status::Error, format!("{}: {e}", i.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()))),
                _ => None,
            })
            .collect();
        if !errors.is_empty() {
            ui.add_space(space::S);
            fotocore::ui_kit::log_lines(ui, "fotoedit-repair-errors", &errors, 200.0);
        }
        ui.add_space(space::M);
        if ui.button(RichText::new(tr!("Schließen")).strong()).clicked() {
            self.open = false;
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        // Zuschneiden offen: Tasten gehören dem Zuschnitt-Werkzeug (Enter, Esc, H, [ ], X …)
        if self.tab == Tab::Crop
            && self.editor.cropping()
            && let Some(size) = self.editor.texture().map(|(_, s)| s)
        {
            let path = self.items[self.cur].path.clone();
            self.editor.keys(ctx, &path, size);
            return;
        }
        self.rating_keys(ctx);
        // Drehen & Zuschneiden: C beginnt den Zuschnitt, [ ] drehen
        if self.tab == Tab::Crop && self.editor_for.as_ref().is_some_and(|(i, _)| *i == self.cur) && !self.editor.busy() {
            let path = self.items[self.cur].path.clone();
            let (crop, left, right) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::C), i.consume_key(Modifiers::NONE, Key::OpenBracket), i.consume_key(Modifiers::NONE, Key::CloseBracket)));
            if crop {
                self.editor.start_crop();
            } else if left {
                self.editor.rotate90(&path, 3);
            } else if right {
                self.editor.rotate90(&path, 1);
            }
        }
        let (esc, enter, v) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::Escape), i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::V)));
        if v {
            self.show_before = !self.show_before;
        }
        if esc {
            if self.pick != Pick::None {
                self.pick = Pick::None;
            } else if !self.saving() {
                self.open = false;
            }
            return;
        }
        if enter && self.can_save(self.cur) {
            self.save_current();
            if self.multi() {
                let next = self.cur + 1;
                self.next_open(next);
            }
        }
        if self.tab != Tab::Advanced {
            return;
        }
        let Some(units) = self.view.source.as_ref().map(|s| s.units()) else { return };
        let (left, right, up, down, big) = ctx.input_mut(|i| {
            let shift = i.modifiers.shift;
            let m = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
            (i.consume_key(m, Key::ArrowLeft), i.consume_key(m, Key::ArrowRight), i.consume_key(m, Key::ArrowUp), i.consume_key(m, Key::ArrowDown), shift)
        });
        let Some(d) = self.items[self.cur].breaks.get_mut(self.sel) else { return };
        let step = units.step as i32 * if big { 8 } else { 1 };
        if left {
            d.shift -= step;
        }
        if right {
            d.shift += step;
        }
        if up {
            d.row = d.row.saturating_sub(d.band.max(1));
        }
        if down {
            d.row = (d.row + d.band.max(1)).min(units.size.1.saturating_sub(1));
        }
    }
}

fn spawn_render(tx: &mpsc::Sender<Msg>, ctx: &egui::Context, idx: usize, src: Arc<Source>, breaks: Option<Vec<Damage>>) {
    let (tx, ctx) = (tx.clone(), ctx.clone());
    std::thread::spawn(move || {
        let result = src
            .render(breaks.as_deref().unwrap_or(&[]))
            .map(|r| {
                let rgb = r.image.to_rgb8();
                let max = crate::MAX_TEXTURE.min(8192);
                let color = if rgb.width() > max || rgb.height() > max {
                    crate::to_color_image(&r.image.thumbnail(max, max))
                } else {
                    ColorImage::from_rgb([rgb.width() as usize, rgb.height() as usize], rgb.as_raw())
                };
                (color, Arc::new(rgb))
            })
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(Msg::Rendered { idx, breaks, result });
        ctx.request_repaint();
    });
}

/// Speichert eine Reparatur (Original ersetzen, wo das Format es erlaubt, sonst Kopie).
fn save_job(job: &SaveJob) -> anyhow::Result<(PathBuf, Option<PathBuf>)> {
    let source = match &job.source {
        Some(s) => s.clone(),
        None => Arc::new(Source::load(&job.path, job.lossless, job.band)?),
    };
    let overwrite = job.overwrite && crate::ops::can_overwrite(&job.path);
    let dest = if overwrite { job.path.clone() } else { crate::ops::copy_path(&job.path) };
    // vor dem Ersetzen sichern, damit sich die Reparatur rückgängig machen lässt
    let backup = if overwrite { Some(fotocore::activity::backup_before_edit(&job.path)?) } else { None };
    if let Err(e) = source.save_edited(&job.breaks, &job.steps, &dest) {
        if let Some(b) = &backup {
            let _ = std::fs::remove_file(b);
        }
        return Err(e);
    }
    log::info!("Reparatur gespeichert: {} ({} Bruchstelle(n), {} Bearbeitungsschritt(e))", dest.display(), job.breaks.len(), job.steps.len());
    Ok((dest, backup))
}

/// Schieberegler mit Zahlenfeld (zum Eintippen) und Knöpfen für einen Schritt zurück/vor.
/// `true`, wenn sich der Wert geändert hat.
fn stepper(ui: &mut egui::Ui, v: &mut i32, range: std::ops::RangeInclusive<i32>, step: i32, arrows: [&str; 2]) -> bool {
    let before = *v;
    let (lo, hi) = (*range.start(), *range.end());
    ui.horizontal(|ui| {
        if ui.small_button(arrows[0]).clicked() {
            *v = (*v - step).max(lo);
        }
        ui.spacing_mut().slider_width = (ui.available_width() - 110.0).max(60.0);
        ui.add(egui::Slider::new(v, range).step_by(step.max(1) as f64).suffix(" px").clamping(egui::SliderClamping::Always));
        if ui.small_button(arrows[1]).clicked() {
            *v = (*v + step).min(hi);
        }
    });
    *v != before
}
