//! Videoansicht: Wiedergabe und Bedienleiste kommen aus `fotovideo` (gemeinsam mit fotoLib),
//! hier nur Kontextmenü, Info-Zeile, Vollbild und das Speichern der Einstellungen.

use super::*;

/// Farben von fotoViewer für die Videoansicht.
const COLORS: fotovideo::Colors = fotovideo::Colors { accent: ACCENT, bar: crate::theme::BAR, error: crate::theme::ERROR };

impl App {
    pub(super) fn current_is_video(&self) -> bool {
        self.current().is_some_and(fotocore::group::is_video)
    }

    /// Pro Frame: Player zum aktuellen Video passend halten, Infos anfordern.
    pub(super) fn sync_video(&mut self, ctx: &egui::Context) {
        let cur = if self.mode == Mode::Single { self.current().map(Path::to_path_buf) } else { None };
        let cur_video = cur.filter(|c| fotocore::group::is_video(c));
        if let Some(cur) = &cur_video {
            if !self.video_info.contains_key(cur) && self.video_info_requested.insert(cur.clone()) {
                self.loader.want_video_info(cur.clone());
            }
        }
        self.video.sync(ctx, cur_video.as_deref());
        self.video_status();
    }

    /// Fehler beim Starten in die Statuszeile.
    fn video_status(&mut self) {
        if let Some(e) = self.video.take_error() {
            self.status(tr!("Video kann nicht abgespielt werden: {e}", e), true);
        }
    }

    /// Leertaste / Klick: Abspielen bzw. Pause.
    pub(super) fn play_toggle(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        self.video.toggle(ctx, &cur);
        self.video_status();
    }

    /// Punkt-Taste: ein Bild weiter (hält an).
    pub(super) fn next_frame(&mut self) {
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        self.video.next_frame(&cur);
    }

    /// Umschalt+S: aktuelles Bild als JPEG neben dem Video speichern (Ergebnis in `video_view`).
    pub(super) fn save_frame(&mut self) {
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        match self.video.save_frame(&cur, None) {
            Ok(()) => self.status(tr!("Bild wird gespeichert …"), false),
            Err(e) => self.status(tr!("Bild speichern nicht möglich: {e}", e), true),
        }
    }

    /// „Bild speichern unter …“: Zielordner wählen.
    pub(super) fn save_frame_as(&mut self) {
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        match self.video.save_frame_as(&cur) {
            Ok(true) => self.status(tr!("Bild wird gespeichert …"), false),
            Ok(false) => {}
            Err(e) => self.status(tr!("Bild speichern nicht möglich: {e}", e), true),
        }
    }

    pub(super) fn set_repeat(&mut self, on: bool) {
        self.video.repeat = on;
        save_repeat(on);
        self.status(if on { tr!("Wiederholen an (L)") } else { tr!("Wiederholen aus (L)") }, false);
    }

    pub(super) fn set_audio(&mut self, volume: u32, muted: bool) {
        self.video.set_audio(volume, muted);
    }

    /// Gibt die Datei frei, falls sie gerade abgespielt wird (vor dem Löschen).
    pub(super) fn release_video(&mut self, files: &[PathBuf]) {
        self.video.release(files);
    }

    /// Im externen Player öffnen (VLC oder Standardprogramm von Windows).
    pub(super) fn open_external(&mut self, path: &Path, with_vlc: bool) {
        self.video.pause();
        let result = if with_vlc { fotovideo::open_in_vlc(path) } else { shell::open_default(path) };
        if let Err(e) = result {
            self.status(tr!("Öffnen nicht möglich: {e}", e = format!("{e:#}")), true);
        }
    }

    /// Einträge für Videos im Kontextmenü / in der Leiste.
    pub(super) fn video_menu_items(&mut self, ui: &mut egui::Ui, path: &Path) {
        if fotovideo::vlc_exe().is_some() && ui.button(tr!("Mit VLC öffnen")).clicked() {
            self.open_external(path, true);
            ui.close();
        }
        if ui.button(tr!("Im Standardplayer öffnen")).clicked() {
            self.open_external(path, false);
            ui.close();
        }
    }

    pub(super) fn video_view(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        let view = ui.max_rect();
        self.view_rect = Some(view);
        let poster = self.textures.get(&cur).map(|t| (t.handle.id(), t.handle.resolution_vec2()));
        let show = fotovideo::Show {
            path: &cur,
            poster,
            loading: !self.errors.contains_key(&cur),
            duration: self.video_info.get(&cur).and_then(|i| i.duration),
        };
        let out = self.video.show(ui, view, show, COLORS);
        self.video_status();
        if out.open_default {
            self.open_external(&cur, false);
        }
        if out.repeat_changed {
            let on = self.video.repeat;
            self.set_repeat(on);
        }
        match &out.saved {
            Some(Ok(p)) => {
                let name = p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                self.status(tr!("Bild gespeichert: {name}", name), false);
            }
            Some(Err(e)) => self.status(tr!("Bild speichern nicht möglich: {e}", e = e.clone()), true),
            None => {}
        }
        let resp = out.area;
        let area = resp.rect;
        self.drag_window(&ctx, &resp, !self.video.zoomed());
        if resp.double_clicked() {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        }
        resp.context_menu(|ui| {
            let label = if out.playing { tr!("Pause") } else { tr!("Abspielen") };
            if ui.button(label).clicked() {
                self.play_toggle(&ctx);
                ui.close();
            }
            if ui.button(tr!("Ein Bild weiter (.)")).clicked() {
                self.next_frame();
                ui.close();
            }
            if ui.button(tr!("Bild als JPEG speichern (Umschalt+S)")).clicked() {
                self.save_frame();
                ui.close();
            }
            if ui.button(tr!("Bild speichern unter …")).clicked() {
                ui.close();
                self.save_frame_as();
            }
            if self.video.zoomed() && ui.button(tr!("Zoom zurücksetzen (Strg+0)")).clicked() {
                self.video.reset_zoom();
                ui.close();
            }
            let mut rep = self.video.repeat;
            if ui.checkbox(&mut rep, tr!("Wiederholen (L)")).clicked() {
                self.set_repeat(rep);
                ui.close();
            }
            ui.separator();
            self.new_window_item(ui, &cur);
            self.video_menu_items(ui, &cur);
            self.common_menu_items(ui, &cur);
        });
        // Mausrad zoomt (in fotovideo), Strg+Rad blättert
        self.wheel_navigation(&ctx, &resp, true);

        // Info oben links
        if self.show_info {
            let painter = ui.painter_at(area);
            let mut parts = vec![self.info_for(&cur).line.clone()];
            if let Some(i) = self.video_info.get(&cur) {
                if let Some(d) = i.duration {
                    parts.push(fotocore::video::fmt_duration(d));
                }
                if let Some([w, h]) = i.size {
                    parts.push(format!("{w} × {h}"));
                }
            }
            if self.fullscreen || self.minimal {
                let name = cur.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
                parts.insert(0, format!("{} / {}  ·  {name}", self.index + 1, self.groups.len()));
            }
            parts.retain(|p| !p.is_empty());
            let galley = painter.layout_no_wrap(parts.join("  ·  "), FontId::proportional(fotocore::theme::font::CAPTION), Color32::from_gray(230));
            let pos = pos2(area.left() + 10.0, area.top() + 10.0);
            painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand(5.0), 4.0, Color32::from_black_alpha(150));
            painter.galley(pos, galley, Color32::WHITE);
        }
    }
}

/// Einstellung „Wiederholen“ lesen/speichern (Registry, damit sie über Neustarts bleibt;
/// unter macOS/Linux als Datei `fotoviewer-repeat` im fotoSync-Ordner).
#[cfg(not(windows))]
pub(super) fn load_repeat() -> bool {
    std::fs::read_to_string(fotocore::paths::app_dir().join("fotoviewer-repeat")).is_ok_and(|s| s.trim() == "1")
}

#[cfg(not(windows))]
fn save_repeat(on: bool) {
    let _ = std::fs::create_dir_all(fotocore::paths::app_dir());
    let _ = std::fs::write(fotocore::paths::app_dir().join("fotoviewer-repeat"), if on { "1" } else { "0" });
}

#[cfg(windows)]
pub(super) fn load_repeat() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\fotoViewer").and_then(|k| k.get_value::<u32, _>("VideoRepeat")).map(|v| v != 0).unwrap_or(false)
}

#[cfg(windows)]
fn save_repeat(on: bool) {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    if let Ok((k, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\fotoViewer") {
        let _ = k.set_value("VideoRepeat", &(on as u32));
    }
}
