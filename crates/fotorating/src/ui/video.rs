//! Videos in fotoLib: Wiedergabe in der Einzelansicht (Player und Bedienleiste aus der Crate
//! `fotovideo`, gemeinsam mit fotoViewer) und Kennzeichen mit Dauer in der Galerie.
//!
//! Bedienung wie im fotoViewer: Leertaste oder Klick = Abspielen/Pause, M = stumm,
//! L = Wiederholen, Zeitleiste und Lautstärke in der Leiste unter dem Video.
//!
//! `FOTORATING_VIDEO_SHOTS=<ordner>`: wartet, bis ein neuer Startordner eingelesen ist, nimmt die
//! Galerie und ein laufendes Video auf und beendet das Programm (Prüfung ohne Maus/Tastatur).

use super::*;
use fotocore::tr;

/// Farben der Videoansicht in fotoLib.
const COLORS: fotovideo::Colors = fotovideo::Colors { accent: st::ACCENT, bar: st::PANEL, error: st::REJECT };

/// Zustand der Bildschirmfotos für `FOTORATING_VIDEO_SHOTS`.
pub(super) struct VideoShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
    /// Bildschirmfoto gespeichert (kommt erst mit einem späteren Frame)
    saved: Arc<std::sync::atomic::AtomicBool>,
}

impl VideoShots {
    pub(super) fn from_env() -> Option<VideoShots> {
        let dir = std::env::var_os("FOTORATING_VIDEO_SHOTS")?;
        Some(VideoShots { dir: PathBuf::from(dir), step: 0, at: Instant::now(), taken: false, saved: Default::default() })
    }
}

/// Neue Videoansicht mit den gespeicherten Einstellungen (bei Bildschirmfotos stumm).
pub(super) fn new_pane(s: &Settings) -> fotovideo::VideoPane {
    let muted = s.video_muted || std::env::var_os("FOTORATING_VIDEO_SHOTS").is_some();
    let mut v = fotovideo::VideoPane::new(s.video_volume, muted, s.video_repeat);
    // Mausrad zoomt ins Video, Ziehen verschiebt (wie im fotoViewer)
    v.zoomable = true;
    v
}

impl App {
    /// Videodatei der aktuellen Aufnahme, wenn sie als Video angezeigt wird.
    pub(super) fn current_video(&self) -> Option<PathBuf> {
        let g = self.current()?;
        let p = g.display(self.raw_mode)?;
        (g.video() == Some(p)).then(|| p.to_path_buf())
    }

    /// Pro Frame: Wiedergabe zum sichtbaren Video passend halten (nur in der Einzelansicht;
    /// Dialoge, die Dateien löschen oder umbenennen, beenden die Wiedergabe).
    pub(super) fn sync_video(&mut self, ctx: &egui::Context) {
        let busy = self.purge_dialog.is_some() || self.purge_job.is_some() || self.event_dialog.is_some();
        let visible = if self.mode == Mode::Loupe && !busy { self.current_video() } else { None };
        self.video.sync(ctx, visible.as_deref());
        self.video_status();
    }

    /// Fehler beim Starten in die Statuszeile.
    fn video_status(&mut self) {
        if let Some(e) = self.video.take_error() {
            self.set_status(tr!("Video kann nicht abgespielt werden: {e}", e), true);
        }
    }

    fn save_video_settings(&mut self) {
        self.settings.video_volume = self.video.volume;
        if std::env::var_os("FOTORATING_VIDEO_SHOTS").is_none() {
            self.settings.video_muted = self.video.muted;
        }
        self.settings.video_repeat = self.video.repeat;
        self.settings.save();
    }

    fn set_video_repeat(&mut self, on: bool) {
        self.video.repeat = on;
        self.save_video_settings();
        self.set_status(if on { tr!("Wiederholen an (L)") } else { tr!("Wiederholen aus (L)") }, false);
    }

    /// Tasten in der Einzelansicht eines Videos (Leertaste, M, L, Punkt, + / −). `true` = verarbeitet.
    pub(super) fn video_key(&mut self, ctx: &egui::Context, k: Key) -> bool {
        if self.mode != Mode::Loupe {
            return false;
        }
        let Some(path) = self.current_video() else { return false };
        match k {
            Key::Space => {
                self.video.toggle(ctx, &path);
                self.video_status();
            }
            Key::M => {
                self.video.set_audio(self.video.volume, !self.video.muted);
                self.save_video_settings();
            }
            Key::L => self.set_video_repeat(!self.video.repeat),
            Key::Period => self.video.next_frame(&path),
            Key::Plus | Key::Equals => self.video.zoom_by(1.25),
            Key::Minus => self.video.zoom_by(0.8),
            _ => return false,
        }
        true
    }

    fn open_video_external(&mut self, path: &Path, with_vlc: bool) {
        self.video.pause();
        let result = if with_vlc { fotovideo::open_in_vlc(path) } else { fotocore::os::open(path) };
        if let Err(e) = result {
            self.set_status(tr!("Öffnen nicht möglich: {e}", e = format!("{e:#}")), true);
        }
    }

    /// Einzelansicht eines Videos: Standbild aus dem Vorschau-Cache, Wiedergabe, Leiste.
    pub(super) fn video_loupe(&mut self, ui: &mut egui::Ui, rect: Rect, path: &Path) {
        let ctx = ui.ctx().clone();
        self.want_info(path, 950);
        self.want_image(path, Level::Screen, 900);
        self.want_image(path, Level::Thumb, 880);
        ui.painter_at(rect).rect_filled(rect, 0.0, st::IMAGE_BG);
        let poster = self.tex.best(path, Level::Screen).map(|(t, _)| (t.id(), t.resolution_vec2()));
        let failed = [Level::Thumb, Level::Screen].iter().all(|l| self.tex.failed.contains_key(&(path.to_path_buf(), *l)));
        let show = fotovideo::Show { path, poster, loading: !failed, duration: self.infos.get(path).and_then(|i| i.duration) };
        let out = self.video.show(ui, rect, show, COLORS);
        self.video_status();
        if out.open_default {
            self.open_video_external(path, false);
        }
        if out.repeat_changed {
            let on = self.video.repeat;
            self.set_video_repeat(on);
        }
        if out.audio_changed {
            self.save_video_settings();
        }
        match &out.saved {
            Some(Ok(p)) => {
                let name = p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                self.set_status(tr!("Bild gespeichert: {name}", name), false);
            }
            Some(Err(e)) => self.set_status(tr!("Bild speichern nicht möglich: {e}", e = e.clone()), true),
            None => {}
        }
        let p = path.to_path_buf();
        out.area.context_menu(|ui| {
            if ui.button(if out.playing { tr!("Pause (Leertaste)") } else { tr!("Abspielen (Leertaste)") }).clicked() {
                self.video.toggle(&ctx, &p);
                ui.close();
            }
            if ui.button(tr!("Ein Bild weiter (.)")).clicked() {
                self.video.next_frame(&p);
                ui.close();
            }
            if ui.button(tr!("Bild als JPEG speichern")).clicked() {
                if let Err(e) = self.video.save_frame(&p, None) {
                    self.set_status(tr!("Bild speichern nicht möglich: {e}", e), true);
                }
                ui.close();
            }
            if ui.button(tr!("Bild speichern unter …")).clicked() {
                ui.close();
                if let Err(e) = self.video.save_frame_as(&p) {
                    self.set_status(tr!("Bild speichern nicht möglich: {e}", e), true);
                }
            }
            let mut rep = self.video.repeat;
            if ui.checkbox(&mut rep, tr!("Wiederholen (L)")).clicked() {
                self.set_video_repeat(rep);
                ui.close();
            }
            if fotovideo::vlc_exe().is_some() && ui.button(tr!("Mit VLC öffnen")).clicked() {
                self.open_video_external(&p, true);
                ui.close();
            }
            if ui.button(tr!("Im Standardplayer öffnen")).clicked() {
                self.open_video_external(&p, false);
                ui.close();
            }
            ui.separator();
            self.photo_menu(ui);
        });
        self.video_status();
    }

    /// Video-Kennzeichen (Abspielsymbol, Dauer) auf einer Miniatur der Galerie.
    pub(super) fn video_badge(&mut self, painter: &egui::Painter, path: &Path, thumb: Rect, prio: i64) {
        self.want_info(path, prio - 1);
        fotovideo::paint_video_badge(painter, thumb, self.infos.get(path).and_then(|i| i.duration));
    }

    /// Testhilfe `FOTORATING_VIDEO_SHOTS`: Ordner einlesen, Galerie und laufendes Video
    /// aufnehmen, Video anhalten, mit R auf das Standbild (PNG gleichen Namens) wechseln, beenden.
    pub(super) fn run_video_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 4] = ["video-1-galerie", "video-2-wiedergabe", "video-3-pause", "video-4-standbild"];
        let Some(s) = &mut self.video_shots else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        if self.pending_open.is_some() {
            // Startordner ist neu und wird gerade eingelesen (wie „Ordner hinzufügen“)
            s.at = Instant::now();
            return;
        }
        // Galerie: warten, bis Miniaturen und Videodauern geladen sind (höchstens 30 s)
        let loading = s.step == 0 && self.loader.busy() > 0 && s.at.elapsed() < Duration::from_secs(30);
        if !s.taken && !loading && s.at.elapsed() > Duration::from_millis(4000) {
            if let Some(name) = NAMES.get(s.step) {
                let path = s.dir.join(format!("{name}.png"));
                let saved = s.saved.clone();
                saved.store(false, std::sync::atomic::Ordering::SeqCst);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                    saved.store(true, std::sync::atomic::Ordering::SeqCst);
                });
            }
            let videos = self.view.iter().filter(|&&i| self.groups[i].video().is_some()).count();
            let player = self.video.player().map(|p| format!("{:?}, {} Bilder, {:.1} s / {:?}", p.state(), p.frames(), p.time(), p.length()));
            log::info!("Video-Prüfung {}: {} Aufnahmen, davon {videos} Videos; Player: {player:?}", NAMES.get(s.step).unwrap_or(&"?"), self.view.len());
            s.taken = true;
        }
        let s = self.video_shots.as_mut().unwrap();
        // erst weiter, wenn das Bild gespeichert ist (kommt mit einem späteren Frame)
        if s.taken && s.saved.load(std::sync::atomic::Ordering::SeqCst) && s.at.elapsed() > Duration::from_millis(5000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                1 => {
                    // erstes Video in der Einzelansicht (startet von selbst), Video+PNG bevorzugt
                    let still = self.view.iter().position(|&i| self.groups[i].video_still().is_some());
                    if let Some(pos) = still.or_else(|| self.view.iter().position(|&i| self.groups[i].video().is_some())) {
                        self.cur = pos;
                    }
                    self.mode = Mode::Loupe;
                }
                2 => {
                    self.video_key(ctx, Key::Space);
                }
                3 => {
                    // wie Taste R: Video+PNG zeigt das Standbild
                    self.raw_mode = true;
                }
                n if n >= NAMES.len() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            };
        }
    }
}
