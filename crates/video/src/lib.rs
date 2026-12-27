//! Videowiedergabe für fotoViewer und fotoLib.
//!
//! * [`vlc`] – Player über libvlc (zur Laufzeit geladen, VLC 3.x)
//! * [`VideoPane`] – Videoansicht: Standbild, Wiedergabe, Bedienleiste (Abspielen/Pause,
//!   Zeitleiste, Wiederholen, Ton). Kontextmenü, Doppelklick, Tasten und das Speichern der
//!   Einstellungen bleiben beim Programm; es bekommt dafür die Bildfläche zurück ([`Output`]).
//!   Dazu Einzelbild vorwärts, das aktuelle Bild als JPEG speichern ([`VideoPane::save_frame`])
//!   und – wenn das Programm es einschaltet ([`VideoPane::zoomable`]) – Zoom mit dem Mausrad.
//!
//! Vorschaubild und Dauer über die Windows-Shell liegen in [`fotocore::video`].

pub mod vlc;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use egui::{pos2, vec2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, TextureId, Vec2};
use fotocore::tr;
use fotocore::video::fmt_duration;

pub use vlc::{vlc_exe, Player, State};

/// Höhe der Bedienleiste unter dem Video.
pub const BAR_H: f32 = 44.0;

/// Farben des Programms.
#[derive(Debug, Clone, Copy)]
pub struct Colors {
    /// Hervorhebung (Zeitleiste, Symbole beim Darüberfahren)
    pub accent: Color32,
    /// Hintergrund der Bedienleiste
    pub bar: Color32,
    /// Fehlermeldung
    pub error: Color32,
}

/// Was die Ansicht für das angezeigte Video braucht.
pub struct Show<'a> {
    pub path: &'a Path,
    /// Standbild (Vorschau), bis das erste Videobild da ist: Textur und Größe
    pub poster: Option<(TextureId, Vec2)>,
    /// Standbild lädt noch (Ladekreis statt leerer Fläche)
    pub loading: bool,
    /// Dauer in Sekunden, falls schon bekannt (VLC liefert sie erst beim Abspielen)
    pub duration: Option<f64>,
}

/// Ergebnis von [`VideoPane::show`].
pub struct Output {
    /// Bildfläche über der Leiste (für Kontextmenü, Doppelklick, Mausrad des Programms)
    pub area: egui::Response,
    /// Spielt gerade (oder öffnet)
    pub playing: bool,
    /// „Im Standardplayer öffnen“ wurde geklickt (nach einem Fehler)
    pub open_default: bool,
    /// Wiederholen wurde umgeschaltet (Programm speichert [`VideoPane::repeat`])
    pub repeat_changed: bool,
    /// Lautstärke/Stumm wurden geändert
    pub audio_changed: bool,
    /// Gespeichertes Einzelbild (Datei) bzw. Fehler – für die Statuszeile
    pub saved: Option<Result<PathBuf, String>>,
}

/// Größte Vergrößerung über „eingepasst“ hinaus.
const MAX_ZOOM: f32 = 16.0;

/// Zustand der Videoansicht eines Fensters (höchstens ein Video läuft).
pub struct VideoPane {
    player: Option<Player>,
    /// Video, das nicht abgespielt werden konnte, mit Meldung
    error: Option<(PathBuf, String)>,
    /// Noch nicht abgeholte Fehlermeldung (Statuszeile)
    new_error: Option<String>,
    /// Zuletzt automatisch gestartetes Video (jedes Video startet beim Anzeigen einmal von selbst)
    autoplay: Option<PathBuf>,
    /// Längste Kante der Bildfläche in Pixeln (bekannt nach dem ersten [`VideoPane::show`])
    edge: Option<u32>,
    pub volume: u32,
    pub muted: bool,
    /// Am Ende von vorn beginnen
    pub repeat: bool,
    /// Mausrad zoomt ins Video, Ziehen verschiebt (fotoViewer); sonst bleibt das Rad beim Programm
    pub zoomable: bool,
    /// Bedienleiste weglassen, das Bild füllt die ganze Fläche (Minimalansicht im fotoViewer)
    pub bar_hidden: bool,
    /// Vergrößerung gegenüber „eingepasst“ (1 = ganzes Bild) und Verschiebung, je Video
    zoom: f32,
    pan: Vec2,
    zoom_path: Option<PathBuf>,
    /// Einzelbild wird im Hintergrund als JPEG geschrieben
    saving: Option<mpsc::Receiver<Result<PathBuf, String>>>,
}

impl VideoPane {
    pub fn new(volume: u32, muted: bool, repeat: bool) -> VideoPane {
        VideoPane {
            player: None,
            error: None,
            new_error: None,
            autoplay: None,
            edge: None,
            volume: volume.min(100),
            muted,
            repeat,
            zoomable: false,
            bar_hidden: false,
            zoom: 1.0,
            pan: Vec2::ZERO,
            zoom_path: None,
            saving: None,
        }
    }

    /// Pro Frame aufrufen mit dem gerade sichtbaren Video (`None`: keins sichtbar). Beendet
    /// die Wiedergabe beim Wegblättern und startet jedes Video beim Anzeigen einmal von
    /// selbst (nach Pause oder Ende bleibt es stehen).
    pub fn sync(&mut self, ctx: &egui::Context, visible: Option<&Path>) {
        if self.player.as_ref().is_some_and(|p| Some(p.path.as_path()) != visible) {
            self.player = None;
        }
        let Some(cur) = visible else {
            // kein Video sichtbar: das nächste wieder automatisch starten
            self.autoplay = None;
            return;
        };
        vlc::prewarm();
        let failed = self.error.as_ref().is_some_and(|(p, _)| p == cur);
        if self.player.is_none() && !failed && self.autoplay.as_deref() != Some(cur) && self.edge.is_some() {
            self.autoplay = Some(cur.to_path_buf());
            self.start(ctx, cur, None);
        }
        if let Some(p) = &mut self.player {
            p.update(ctx);
            if self.repeat && p.state() == State::Ended {
                // Wiederholen: am Ende von vorn
                p.seek(0.0);
            }
            if p.is_playing() || self.repeat {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    /// Ein anderer Ordner/eine andere Datei wurde geöffnet: Videos starten wieder von selbst.
    pub fn reset_autoplay(&mut self) {
        self.autoplay = None;
    }

    fn start(&mut self, ctx: &egui::Context, path: &Path, at: Option<f64>) {
        let edge = self.edge.unwrap_or(1920);
        match Player::open(path, ctx, edge, self.volume, self.muted) {
            Ok(mut p) => {
                if let Some(t) = at {
                    p.seek(t);
                }
                self.player = Some(p);
                self.error = None;
            }
            Err(e) => {
                self.error = Some((path.to_path_buf(), e.clone()));
                self.new_error = Some(e);
            }
        }
    }

    /// Fehlermeldung beim Starten seit dem letzten Aufruf (für die Statuszeile).
    pub fn take_error(&mut self) -> Option<String> {
        self.new_error.take()
    }

    /// Abspielen bzw. Pause (Leertaste, Klick); am Ende von vorn.
    pub fn toggle(&mut self, ctx: &egui::Context, path: &Path) {
        match &mut self.player {
            Some(p) if p.path == path => p.toggle(),
            _ => self.start(ctx, path, None),
        }
    }

    /// Springt an eine Stelle (startet das Video, falls es nicht läuft).
    pub fn seek(&mut self, ctx: &egui::Context, path: &Path, secs: f64) {
        match &mut self.player {
            Some(p) if p.path == path => p.seek(secs),
            _ => self.start(ctx, path, Some(secs)),
        }
    }

    pub fn set_audio(&mut self, volume: u32, muted: bool) {
        self.volume = volume.min(100);
        self.muted = muted;
        if let Some(p) = &mut self.player {
            p.set_volume(self.volume, self.muted);
        }
    }

    pub fn pause(&mut self) {
        if let Some(p) = &mut self.player {
            p.pause();
        }
    }

    /// Ein Bild weiter (hält dabei an). Nur vorwärts – VLC kann nicht einzeln zurück.
    pub fn next_frame(&mut self, path: &Path) {
        if let Some(p) = self.player.as_mut().filter(|p| p.path == path) {
            p.next_frame();
        }
    }

    /// Ist ins Video gezoomt?
    pub fn zoomed(&self) -> bool {
        self.zoom > 1.0
    }

    /// Zoom zurück auf „eingepasst“.
    pub fn reset_zoom(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    /// Zoom um einen Faktor um die Bildmitte (Tasten + / −).
    pub fn zoom_by(&mut self, factor: f32) {
        let new = (self.zoom * factor).clamp(1.0, MAX_ZOOM);
        self.pan *= new / self.zoom;
        self.zoom = new;
        if !self.zoomed() {
            self.pan = Vec2::ZERO;
        }
    }

    /// Speichert das gerade gezeigte Bild in Originalgröße als JPEG neben das Video bzw. in
    /// `dir` (`<name>_frame_MM-SS-mmm.jpg`, nie überschreibend), mit Aufnahmezeit =
    /// Videozeit plus Position im XMP. VLC liefert das Bild sofort als PNG, das Umwandeln
    /// läuft im Hintergrund; das Ergebnis kommt über [`Output::saved`].
    pub fn save_frame(&mut self, path: &Path, dir: Option<PathBuf>) -> Result<(), String> {
        if self.saving.is_some() {
            return Err(tr!("Das vorige Bild wird noch gespeichert.").to_string());
        }
        let Some(p) = self.player.as_ref().filter(|p| p.path == path) else {
            return Err(tr!("Das Video läuft nicht – erst abspielen oder anhalten.").to_string());
        };
        let at = p.time();
        let png = std::env::temp_dir().join(format!("fotovideo-frame-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&png);
        p.snapshot(&png)?;
        let (tx, rx) = mpsc::channel();
        let video = path.to_path_buf();
        std::thread::spawn(move || {
            let r = write_frame(&video, &png, at, dir.as_deref()).map_err(|e| format!("{e:#}"));
            let _ = std::fs::remove_file(&png);
            let _ = tx.send(r);
        });
        self.saving = Some(rx);
        Ok(())
    }

    /// „Bild speichern unter …“: hält an, fragt nach dem Zielordner (Start: Ordner des
    /// Videos) und speichert dorthin. `Ok(false)` = abgebrochen.
    pub fn save_frame_as(&mut self, path: &Path) -> Result<bool, String> {
        self.pause();
        let mut dialog = rfd::FileDialog::new().set_title(tr!("Zielordner für das Bild"));
        if let Some(dir) = path.parent() {
            dialog = dialog.set_directory(dir);
        }
        let picked = {
            let _front = fotocore::os::dialog_in_front();
            dialog.pick_folder()
        };
        let Some(dir) = picked else { return Ok(false) };
        self.save_frame(path, Some(dir)).map(|()| true)
    }

    /// Mausrad (Zoom um den Mauszeiger) und Ziehen (verschieben) auf der Bildfläche.
    fn zoom_input(&mut self, ctx: &egui::Context, resp: &egui::Response) {
        if !resp.hovered() && !resp.dragged() {
            return;
        }
        // Strg+Rad bleibt beim Programm (blättern); egui meldet es auch als Zoom
        let (scroll, zd, ctrl_wheel) = ctx.input(|i| {
            let ctrl_wheel = i.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { modifiers, .. } if modifiers.ctrl || modifiers.command));
            (i.smooth_scroll_delta.y, i.zoom_delta(), ctrl_wheel)
        });
        let factor = (scroll * 0.0025).exp() * if ctrl_wheel { 1.0 } else { zd };
        if (factor - 1.0).abs() > 1e-4 && resp.hovered() {
            let old = self.zoom;
            let new = (old * factor).clamp(1.0, MAX_ZOOM);
            if let Some(at) = ctx.input(|i| i.pointer.hover_pos()) {
                // Punkt unter dem Mauszeiger bleibt stehen
                let c = resp.rect.center() + self.pan;
                self.pan = at - (at - c) * (new / old) - resp.rect.center();
            }
            self.zoom = new;
        }
        if self.zoomed() && resp.dragged() {
            self.pan += resp.drag_delta();
        }
        if !self.zoomed() {
            self.pan = Vec2::ZERO;
        }
    }

    /// Gibt eine Datei sofort frei, falls sie gerade abgespielt wird (vor Löschen/Umbenennen).
    pub fn release(&mut self, files: &[PathBuf]) {
        if self.player.as_ref().is_some_and(|p| files.contains(&p.path)) {
            if let Some(p) = self.player.take() {
                p.close();
            }
        }
    }

    /// Beendet jede Wiedergabe sofort und gibt die Datei frei.
    pub fn stop(&mut self) {
        if let Some(p) = self.player.take() {
            p.close();
        }
    }

    /// Spielt `path` gerade?
    pub fn is_playing(&self, path: &Path) -> bool {
        self.player.as_ref().is_some_and(|p| p.path == path && p.is_playing())
    }

    /// Laufender Player (für Diagnose/Tests).
    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }

    /// Zeichnet Video bzw. Standbild und die Bedienleiste in `rect`.
    pub fn show(&mut self, ui: &mut egui::Ui, rect: Rect, show: Show<'_>, colors: Colors) -> Output {
        let ctx = ui.ctx().clone();
        let cur = show.path;
        let edge = (rect.width().max(rect.height()) * ctx.pixels_per_point()) as u32;
        if self.edge.replace(edge).is_none() {
            // jetzt ist die Größe bekannt: sync() kann das Video starten
            ctx.request_repaint();
        }
        let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - if self.bar_hidden { 0.0 } else { BAR_H }), rect.max);
        let area = Rect::from_min_max(rect.min, pos2(rect.right(), bar.top()));
        let resp = ui.allocate_rect(area, if self.zoomable { Sense::click_and_drag() } else { Sense::click() });
        let painter = ui.painter_at(area);
        if self.zoom_path.as_deref() != Some(cur) {
            self.zoom_path = Some(cur.to_path_buf());
            self.reset_zoom();
        }
        if self.zoomable {
            self.zoom_input(&ctx, &resp);
        }

        let player = self.player.as_ref().filter(|p| p.path == cur);
        let state = player.map(Player::state);
        let frame = player.and_then(|p| p.texture()).map(|t| (t.id(), t.resolution_vec2()));
        if let Some((id, s)) = frame.or(show.poster) {
            // Videos werden eingepasst (auch vergrößert), darüber hinaus der eigene Zoom
            let size = s * (area.width() / s.x).min(area.height() / s.y) * self.zoom;
            // nicht über den Rand hinausschieben
            let room = ((size - area.size()) / 2.0).max(Vec2::ZERO);
            self.pan = self.pan.clamp(-room, room);
            painter.image(id, Rect::from_center_size(area.center() + self.pan, size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            if self.zoomed() {
                if resp.hovered() {
                    ctx.set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
                }
                let text = format!("{:.0} %", self.zoom * 100.0);
                let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), Color32::from_gray(230));
                let pos = pos2(area.right() - galley.size().x - 14.0, area.top() + 10.0);
                painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand(5.0), 4.0, Color32::from_black_alpha(150));
                painter.galley(pos, galley, Color32::WHITE);
            }
        } else if show.loading {
            egui::Spinner::new().size(32.0).paint_at(ui, Rect::from_center_size(area.center(), vec2(32.0, 32.0)));
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        let error = self.error.as_ref().filter(|(p, _)| p == cur).map(|(_, e)| e.clone());
        let playing = matches!(state, Some(State::Playing | State::Opening));
        let paused = state == Some(State::Paused);
        let mut open_default = false;
        if let Some(err) = &error {
            let text = tr!("Video kann nicht abgespielt werden:\n{err}", err);
            let galley = painter.layout(text, FontId::proportional(15.0), colors.error, area.width() - 80.0);
            let pos = pos2(area.center().x - galley.size().x / 2.0, area.center().y - galley.size().y - 10.0);
            painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand(10.0), 6.0, Color32::from_black_alpha(200));
            painter.galley(pos, galley, colors.error);
            let r = Rect::from_center_size(area.center() + vec2(0.0, 30.0), vec2(220.0, 30.0));
            if ui.put(r, egui::Button::new(tr!("Im Standardplayer öffnen"))).clicked() {
                open_default = true;
            }
        } else if !playing && !paused {
            // großes Abspielsymbol über dem Standbild
            let c = area.center();
            let hover = resp.hovered();
            painter.circle_filled(c, 38.0, Color32::from_black_alpha(if hover { 190 } else { 140 }));
            paint_play(&painter, c + vec2(3.0, 0.0), 16.0, if hover { colors.accent } else { Color32::WHITE });
        }
        if resp.clicked() && error.is_none() {
            self.toggle(&ctx, cur);
        }
        let (repeat_changed, audio_changed, save, save_as) =
            if self.bar_hidden { (false, false, false, false) } else { self.bar(ui, bar, cur, playing, show.duration, colors) };
        let mut saved = None;
        if save && let Err(e) = self.save_frame(cur, None) {
            saved = Some(Err(e));
        }
        if save_as && let Err(e) = self.save_frame_as(cur) {
            saved = Some(Err(e));
        }
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(r) => {
                    saved = Some(r);
                    self.saving = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.saving = None,
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        Output { area: resp, playing, open_default, repeat_changed, audio_changed, saved }
    }

    /// Bedienleiste: Abspielen/Pause, Einzelbild, Zeit, Zeitleiste, Bild speichern,
    /// Wiederholen, Ton. Gibt (Wiederholen geändert, Ton geändert, Bild speichern, Bild
    /// speichern unter) zurück.
    fn bar(&mut self, ui: &mut egui::Ui, bar: Rect, cur: &Path, playing: bool, duration: Option<f64>, colors: Colors) -> (bool, bool, bool, bool) {
        let ctx = ui.ctx().clone();
        let accent = colors.accent;
        ui.painter().rect_filled(bar, 0.0, colors.bar);
        let player = self.player.as_ref().filter(|p| p.path == cur);
        let length = player.and_then(Player::length).or(duration);
        let time = player.map(Player::time).unwrap_or(0.0);
        let mut seek_to = None;
        let mut toggle = false;
        let mut repeat_toggle = false;
        let (mut step, mut save, mut save_as) = (false, false, false);
        let has_player = player.is_some();
        let saving = self.saving.is_some();
        let (mut volume, mut muted) = (self.volume, self.muted);
        let repeat = self.repeat;

        let inner = bar.shrink2(vec2(12.0, 6.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            // Abspielen/Pause
            let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
            let col = if resp.hovered() { accent } else { Color32::WHITE };
            if playing {
                paint_pause(ui.painter(), r.center(), 8.0, col);
            } else {
                paint_play(ui.painter(), r.center() + vec2(2.0, 0.0), 9.0, col);
            }
            if resp.on_hover_text(if playing { tr!("Pause (Leertaste)") } else { tr!("Abspielen (Leertaste)") }).clicked() {
                toggle = true;
            }
            // Einzelbild vorwärts
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 30.0), Sense::click());
            let col = if !has_player { Color32::from_gray(90) } else if resp.hovered() { accent } else { Color32::WHITE };
            paint_step(ui.painter(), r.center(), 6.0, col);
            if resp.on_hover_text(tr!("Ein Bild weiter (Punkt-Taste) – hält an")).clicked() && has_player {
                step = true;
            }
            let total = length.map(fmt_duration).unwrap_or_else(|| "–:––".into());
            ui.label(RichText::new(format!("{} / {total}", fmt_duration(time))).monospace().size(13.5));
            ui.add_space(6.0);

            // Zeitleiste
            let right = 26.0 + 26.0 + 30.0 + 100.0 + 26.0;
            let w = (ui.available_width() - right).max(60.0);
            let (r, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click_and_drag());
            let track = Rect::from_center_size(r.center(), vec2(r.width(), 4.0));
            let frac = length.map(|l| (time / l).clamp(0.0, 1.0) as f32).unwrap_or(0.0);
            let p = ui.painter();
            p.rect_filled(track, 2.0, Color32::from_gray(60));
            p.rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * frac, track.max.y)), 2.0, accent);
            let knob = pos2(track.left() + track.width() * frac, track.center().y);
            p.circle_filled(knob, if resp.hovered() || resp.dragged() { 7.0 } else { 5.0 }, Color32::WHITE);
            if let (Some(l), Some(pos)) = (length, resp.interact_pointer_pos()) {
                let f = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64;
                if resp.hovered() {
                    resp.clone().on_hover_text_at_pointer(fmt_duration(f * l));
                }
                if resp.clicked() || (resp.dragged() && (f * l - time).abs() > 0.2) {
                    seek_to = Some(f * l);
                }
            } else if resp.hovered() && length.is_some() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ui.add_space(6.0);

            // Bild speichern
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            let col = if !has_player || saving { Color32::from_gray(90) } else if resp.hovered() { accent } else { Color32::WHITE };
            paint_camera(ui.painter(), r, col);
            let resp = resp.on_hover_text(tr!("Aktuelles Bild als JPEG neben dem Video speichern (Umschalt+S) – Rechtsklick: Zielordner wählen"));
            if resp.clicked() && has_player && !saving {
                save = true;
            }
            if has_player && !saving {
                resp.context_menu(|ui| {
                    if ui.button(tr!("Bild speichern unter …")).clicked() {
                        save_as = true;
                        ui.close();
                    }
                });
            }

            // Wiederholen
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            let col = if repeat { accent } else if resp.hovered() { Color32::WHITE } else { Color32::from_gray(140) };
            paint_repeat(ui.painter(), r, col);
            if resp.on_hover_text(if repeat { tr!("Wiederholen an (L)") } else { tr!("Wiederholen aus (L)") }).clicked() {
                repeat_toggle = true;
            }

            // Ton
            let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            paint_speaker(ui.painter(), r, muted || volume == 0, if resp.hovered() { accent } else { Color32::WHITE });
            if resp.on_hover_text(if muted { tr!("Ton an (M)") } else { tr!("Stumm (M)") }).clicked() {
                muted = !muted;
            }
            ui.spacing_mut().slider_width = 90.0;
            if ui.add(egui::Slider::new(&mut volume, 0..=100).show_value(false)).on_hover_text(tr!("Lautstärke {volume} %", volume)).changed() {
                muted = false;
            }
        });

        if toggle {
            self.toggle(&ctx, cur);
        }
        if step {
            self.next_frame(cur);
        }
        if repeat_toggle {
            self.repeat = !self.repeat;
        }
        if let Some(t) = seek_to {
            self.seek(&ctx, cur, t);
        }
        let audio_changed = (volume, muted) != (self.volume, self.muted);
        if audio_changed {
            self.set_audio(volume, muted);
        }
        (repeat_toggle, audio_changed, save, save_as)
    }
}

/// Öffnet ein Video im VLC-Programm.
pub fn open_in_vlc(path: &Path) -> anyhow::Result<()> {
    // Meldungen landen direkt in der Oberfläche
    let exe = vlc_exe().ok_or_else(|| anyhow::anyhow!("{}", tr!("VLC ist nicht installiert.")))?;
    std::process::Command::new(exe).arg(path).spawn().map(|_| ()).map_err(|e| anyhow::anyhow!("{}", tr!("VLC starten: {e}", e)))
}

/// Abspielsymbol (Dreieck) um `c`.
pub fn paint_play(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let pts = vec![c + vec2(-r * 0.75, -r), c + vec2(-r * 0.75, r), c + vec2(r, 0.0)];
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Einzelbild vorwärts: Dreieck mit Strich.
fn paint_step(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    paint_play(p, c + vec2(-r * 0.35, 0.0), r, color);
    p.rect_filled(Rect::from_center_size(c + vec2(r * 0.95, 0.0), vec2(2.5, r * 2.0)), 0.0, color);
}

/// Kamera (Bild speichern).
fn paint_camera(p: &egui::Painter, r: Rect, color: Color32) {
    let c = r.center();
    let body = Rect::from_center_size(c + vec2(0.0, 1.0), vec2(16.0, 11.0));
    p.rect_stroke(body, 2.0, Stroke::new(1.6, color), egui::StrokeKind::Middle);
    p.rect_filled(Rect::from_center_size(pos2(c.x - 2.0, body.top() - 1.5), vec2(6.0, 3.0)), 1.0, color);
    p.circle_stroke(body.center(), 3.2, Stroke::new(1.6, color));
}

fn paint_pause(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    for dx in [-r * 0.55, r * 0.55] {
        p.rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(r * 0.6, r * 2.0)), 1.0, color);
    }
}

/// Wiederholen-Symbol: zwei Bögen mit Pfeilspitzen (gezeichnet).
fn paint_repeat(p: &egui::Painter, r: Rect, color: Color32) {
    let c = r.center();
    let rad = 7.0;
    let stroke = Stroke::new(1.8, color);
    for (a0, a1) in [(0.35f32, 2.8f32), (3.5, 5.95)] {
        let pts: Vec<Pos2> = (0..=12)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / 12.0;
                c + vec2(a.cos(), a.sin()) * rad
            })
            .collect();
        let end = *pts.last().unwrap();
        let dir = vec2(-(a1).sin(), (a1).cos());
        p.add(egui::Shape::line(pts, stroke));
        let n = vec2(-dir.y, dir.x);
        p.add(egui::Shape::convex_polygon(vec![end + dir * 3.5, end - dir * 1.5 + n * 3.0, end - dir * 1.5 - n * 3.0], color, Stroke::NONE));
    }
}

fn paint_speaker(p: &egui::Painter, r: Rect, muted: bool, color: Color32) {
    let c = r.center() + vec2(-4.0, 0.0);
    p.rect_filled(Rect::from_center_size(c + vec2(-3.0, 0.0), vec2(4.0, 6.0)), 0.0, color);
    p.add(egui::Shape::convex_polygon(vec![c + vec2(-1.0, -3.0), c + vec2(4.0, -7.0), c + vec2(4.0, 7.0), c + vec2(-1.0, 3.0)], color, Stroke::NONE));
    let s = Stroke::new(1.6, color);
    if muted {
        let x = c + vec2(10.0, 0.0);
        p.line_segment([x + vec2(-3.0, -3.0), x + vec2(3.0, 3.0)], s);
        p.line_segment([x + vec2(-3.0, 3.0), x + vec2(3.0, -3.0)], s);
    } else {
        for (rad, a) in [(6.0f32, 0.8f32), (10.0, 0.75)] {
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let t = -a + 2.0 * a * i as f32 / 8.0;
                    c + vec2(rad * t.cos(), rad * t.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, s));
        }
    }
}

/// Kennzeichen für Videos in der Galerie: Abspielsymbol und Dauer (unten links in `thumb`).
pub fn paint_video_badge(p: &egui::Painter, thumb: Rect, duration: Option<f64>) {
    let text = duration.map(fmt_duration).unwrap_or_default();
    let galley = p.layout_no_wrap(text, FontId::proportional(12.5), Color32::WHITE);
    let h = 16.0;
    let w = 16.0 + if galley.size().x > 0.0 { galley.size().x + 4.0 } else { 0.0 };
    let r = Rect::from_min_size(pos2(thumb.left() + 6.0, thumb.bottom() - h - 6.0), vec2(w, h));
    p.rect_filled(r, 3.0, Color32::from_black_alpha(170));
    paint_play(p, pos2(r.left() + 8.5, r.center().y), 4.5, Color32::WHITE);
    p.galley(pos2(r.left() + 16.0, r.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
}

/// Dateiname für ein gespeichertes Einzelbild: `<name>_frame_MM-SS-mmm.jpg` (Stunden davor,
/// wenn nötig).
fn frame_name(stem: &str, secs: f64) -> String {
    let ms = (secs.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, f) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 { format!("{stem}_frame_{h}-{m:02}-{s:02}-{f:03}.jpg") } else { format!("{stem}_frame_{m:02}-{s:02}-{f:03}.jpg") }
}

/// PNG von VLC → JPEG neben dem Video bzw. in `dir` (Qualität 95), Aufnahmezeit im
/// eingebetteten XMP.
fn write_frame(video: &Path, png: &Path, at: f64, dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    use anyhow::Context;
    use std::io::Write;
    let img = image::open(png).context("Bild von VLC lesen")?.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95).encode_image(&img).context("JPEG erzeugen")?;
    let meta = fotocore::meta::read(video, true);
    if meta.source == "Video"
        && let Some(t) = meta.taken
        && let Some(t) = t.checked_add_signed(chrono::Duration::milliseconds((at * 1000.0) as i64))
    {
        let extra = fotocore::xmp::Extra { taken: Some(t.format("%Y-%m-%dT%H:%M:%S").to_string()), ..Default::default() };
        jpeg = fotocore::xmp::embed_in_jpeg_with(&jpeg, &fotocore::xmp::Labels::default(), &extra, &fotocore::xmp::now_string()).context("Aufnahmezeit eintragen")?;
    }
    let dir = match dir {
        Some(d) => d,
        None => video.parent().context("Ordner des Videos")?,
    };
    let stem = video.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let base = frame_name(&stem, at);
    // nie überschreiben: bei gleichem Namen _2, _3 …
    for n in 1..1000 {
        let name = if n == 1 { base.clone() } else { base.replace(".jpg", &format!("_{n}.jpg")) };
        let target = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut f) => {
                f.write_all(&jpeg).with_context(|| format!("{} schreiben", target.display()))?;
                return Ok(target);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("{} anlegen", target.display())),
        }
    }
    anyhow::bail!("Kein freier Dateiname für {base}")
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Die Ansicht zeichnet ohne VLC (Standbild, Leiste) und meldet keinen Fehler, solange
    /// nichts abgespielt wird.
    #[test]
    fn pane_draws_without_player() {
        let ctx = egui::Context::default();
        let mut pane = VideoPane::new(80, true, false);
        let path = PathBuf::from("X:/gibt/es/nicht.mov");
        let mut out = None;
        let mut full = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = ui.max_rect();
            out = Some(pane.show(ui, rect, Show { path: &path, poster: None, loading: true, duration: Some(83.0) }, Colors { accent: Color32::LIGHT_BLUE, bar: Color32::BLACK, error: Color32::RED }));
        });
        full.textures_delta.clear();
        let out = out.unwrap();
        assert!(!out.playing && !out.open_default && !out.repeat_changed && !out.audio_changed);
        assert!(pane.take_error().is_none());
        assert!(!pane.is_playing(&path));
        // Wegblättern beendet nichts Falsches
        pane.sync(&ctx, None);
        assert!(pane.player().is_none());
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn frame_names() {
        assert_eq!(frame_name("VID_0001", 12.3456), "VID_0001_frame_00-12-346.jpg");
        assert_eq!(frame_name("Urlaub", 3725.0), "Urlaub_frame_1-02-05-000.jpg");
        assert_eq!(frame_name("x", -1.0), "x_frame_00-00-000.jpg");
    }

    #[test]
    fn frame_written_next_to_video_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("fotovideo-frame-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Clip.MP4");
        std::fs::write(&video, b"kein echtes Video").unwrap();
        let png = dir.join("in.png");
        image::RgbImage::from_pixel(64, 36, image::Rgb([200, 100, 50])).save(&png).unwrap();
        let a = write_frame(&video, &png, 2.5, None).unwrap();
        let b = write_frame(&video, &png, 2.5, None).unwrap();
        // eigener Zielordner
        let other = dir.join("Ziel");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(write_frame(&video, &png, 2.5, Some(&other)).unwrap(), other.join("Clip_frame_00-02-500.jpg"));
        assert_eq!(a.file_name().unwrap(), "Clip_frame_00-02-500.jpg");
        assert_eq!(b.file_name().unwrap(), "Clip_frame_00-02-500_2.jpg");
        let img = image::open(&a).unwrap();
        assert_eq!((img.width(), img.height()), (64, 36));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ganzer Weg mit VLC: Video (Kopie) abspielen, ein Bild weiter, Bild speichern:
    /// `FOTOVIEWER_TEST_VIDEO=<datei.mp4> cargo test -p fotovideo save_frame_with_vlc -- --ignored`
    #[test]
    #[ignore]
    fn save_frame_with_vlc() {
        let Some(src) = std::env::var_os("FOTOVIEWER_TEST_VIDEO") else { return };
        let dir = std::env::temp_dir().join(format!("fotovideo-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Clip.mp4");
        std::fs::copy(&src, &video).unwrap();
        let ctx = egui::Context::default();
        let mut pane = VideoPane::new(0, true, false);
        pane.start(&ctx, &video, None);
        std::thread::sleep(Duration::from_secs(2));
        pane.pause();
        std::thread::sleep(Duration::from_millis(300));
        pane.next_frame(&video);
        std::thread::sleep(Duration::from_millis(300));
        pane.save_frame(&video, None).expect("speichern");
        assert!(pane.save_frame(&video, None).is_err(), "zweites Speichern wartet");
        let saved = pane.saving.take().unwrap().recv_timeout(Duration::from_secs(20)).unwrap().expect("JPEG");
        println!("{}", saved.display());
        assert!(saved.file_name().unwrap().to_string_lossy().starts_with("Clip_frame_00-0"));
        assert_eq!(image::ImageFormat::from_path(&saved).unwrap(), image::ImageFormat::Jpeg);
        let img = image::open(&saved).unwrap();
        assert_eq!((img.width(), img.height()), (1920, 1080));
        pane.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
