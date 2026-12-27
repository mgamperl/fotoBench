//! Fenster: Einzelbild, Galerie, Zuschneiden, Größe ändern, Speichern.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, TextureFilter,
    TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use fotocore::group::{ext_label, Group};
use fotocore::tr;

use fotoedit::ops::Op;
use crate::loader::{Job, Loader, Msg};
use crate::shell;

mod mcp;
mod rating;
mod video_view;
mod views;
pub(crate) mod window;

use crate::theme::{ACCENT, BG};

fn tex_options() -> TextureOptions {
    TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR }
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
    Single,
    Gallery,
}

/// Was nach dem Speichern-Dialog passieren soll.
#[derive(Clone, Copy, PartialEq)]
enum After {
    Nothing,
    Go(usize),
    Variant(usize),
    Gallery,
    Quit,
}

struct Tex {
    handle: TextureHandle,
    full: bool,
    /// Größe des Originals (die Vorschau kann kleiner sein).
    orig: [usize; 2],
}

struct ResizeDlg {
    orig: [u32; 2],
    w: u32,
    h: u32,
    keep: bool,
}

struct Info {
    line: String,
}

pub struct App {
    loader: Loader,
    rx: Receiver<Msg>,
    dir: Option<PathBuf>,
    groups: Vec<Group>,
    index: usize,
    variant: usize,
    folder_loaded: bool,
    textures: HashMap<PathBuf, Tex>,
    errors: HashMap<PathBuf, String>,
    last_jobs: Vec<Job>,
    thumbs: HashMap<PathBuf, Option<TextureHandle>>,
    thumb_requested: HashSet<PathBuf>,
    mode: Mode,
    gallery_sel: usize,
    gallery_scroll_to: bool,
    gallery_cols: usize,
    gallery_rows_visible: usize,
    gallery_offset: f32,
    gallery_view_h: f32,
    thumb_size: f32,
    zoom: Option<f32>,
    pan: Vec2,
    fullscreen: bool,
    /// Nur das Bild, ohne Leisten und Fensterrahmen (Strg+M, `window.rs`)
    minimal: bool,
    /// Infozeile vor der Minimalansicht
    info_before: bool,
    /// Fenster über allen anderen (Strg+T)
    on_top: bool,
    wheel_acc: f32,
    resize: Option<ResizeDlg>,
    /// Zuschneiden, Ausrichten, Drehen, Spiegeln, Größe – Stand und Rahmen
    editor: fotoedit::Editor,
    save_dialog: Option<After>,
    /// Fenster „Bild reparieren“
    repair: Option<fotoedit::RepairWindow>,
    status: Option<(String, Instant, bool)>,
    show_info: bool,
    info: HashMap<PathBuf, Info>,
    title: String,
    started: Instant,
    first_image_logged: bool,
    /// Bildbereich des letzten Frames (für Zoom per Taste)
    view_rect: Option<Rect>,
    /// Videowiedergabe (libvlc, gemeinsam mit fotoLib). „Wiederholen“ wird unter
    /// HKCU\Software\fotoViewer gespeichert.
    video: fotovideo::VideoPane,
    video_info: HashMap<PathBuf, fotocore::video::VideoInfo>,
    video_info_requested: HashSet<PathBuf>,
    /// Bewertungen je Gruppe (Schlüssel: Hauptdatei), aus den XMP-Sidecars
    ratings: HashMap<PathBuf, Option<fotocore::xmp::Labels>>,
    was_focused: bool,
    /// Testhilfe `FOTOVIEWER_TEST_CROP=<grad>`: Zuschneiden mit diesem Winkel öffnen
    test_crop: Option<f32>,
    /// Testhilfe `FOTOVIEWER_TEST_FLIP=h|v`: nach dem Laden spiegeln (wie im Kontextmenü)
    test_flip: Option<bool>,
    /// Testhilfe `FOTOVIEWER_TEST_SETTINGS=1`: Menü „Einstellungen“ (Sprache) nach 1 s öffnen
    test_settings: bool,
    /// Gemeinsames Hilfefenster (Tastenkürzel, Handbuch, Versionen)
    help: fotocore::help_window::HelpWindow,
    /// Testhilfe `FOTOVIEWER_TEST_HELP` schon ausgeführt
    help_tested: bool,
    /// Testhilfe `FOTOVIEWER_SCREENSHOT`: (Datei, Zeitpunkte in s)
    screenshots: Option<(PathBuf, Vec<f32>)>,
    /// Anfragen des MCP-Servers an die Oberfläche
    mcp: Option<fotomcp::UiBridge<mcp::UiReq>>,
    /// Beim ersten Start einmal die Hilfe anbieten (`fotocore::help::first_start`)
    welcome: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext, loader: Loader, rx: Receiver<Msg>, start: Option<PathBuf>, started: Instant) -> App {
        let ctx = &cc.egui_ctx;
        crate::theme::apply(ctx);
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        loader.set_ctx(ctx);
        let mut app = App {
            loader,
            rx,
            dir: None,
            groups: Vec::new(),
            index: 0,
            variant: 0,
            folder_loaded: false,
            textures: HashMap::new(),
            errors: HashMap::new(),
            last_jobs: Vec::new(),
            thumbs: HashMap::new(),
            thumb_requested: HashSet::new(),
            mode: Mode::Single,
            gallery_sel: 0,
            gallery_scroll_to: true,
            gallery_cols: 1,
            gallery_rows_visible: 1,
            gallery_offset: 0.0,
            gallery_view_h: 0.0,
            thumb_size: 200.0,
            zoom: None,
            pan: Vec2::ZERO,
            fullscreen: false,
            minimal: false,
            info_before: false,
            on_top: std::env::args().any(|a| a == window::FLAG_ON_TOP),
            wheel_acc: 0.0,
            resize: None,
            editor: fotoedit::Editor::new(),
            save_dialog: None,
            repair: None,
            status: None,
            show_info: true,
            info: HashMap::new(),
            title: String::new(),
            started,
            first_image_logged: false,
            view_rect: None,
            video: {
                let mut v = fotovideo::VideoPane::new(80, std::env::var_os("FOTOVIEWER_SCREENSHOT").is_some(), video_view::load_repeat());
                // Mausrad zoomt wie bei Fotos, Strg+Rad blättert
                v.zoomable = true;
                v
            },
            video_info: HashMap::new(),
            video_info_requested: HashSet::new(),
            ratings: HashMap::new(),
            was_focused: true,
            test_crop: std::env::var("FOTOVIEWER_TEST_CROP").ok().and_then(|v| v.parse().ok()),
            test_flip: std::env::var("FOTOVIEWER_TEST_FLIP").ok().map(|v| !v.eq_ignore_ascii_case("v")),
            test_settings: std::env::var_os("FOTOVIEWER_TEST_SETTINGS").is_some(),
            help: fotocore::help_window::HelpWindow::new(fotocore::help::Page::Viewer),
            help_tested: false,
            screenshots: screenshot_plan(),
            mcp: None,
            welcome: std::env::var_os("FOTOVIEWER_SCREENSHOT").is_none() && fotocore::help::first_start("fotoviewer"),
        };
        // MCP-Server für KI-Assistenten (nur 127.0.0.1, nur im ersten Fenster); nicht bei Testläufen
        if std::env::var_os("FOTOVIEWER_SCREENSHOT").is_none() && std::env::var_os("FOTOVIEWER_NO_MCP").is_none() {
            app.mcp = Some(mcp::start(ctx.clone()));
        }
        app.timing("Fenster erzeugt");
        if let Some(p) = start {
            app.set_start(p, false);
        }
        // Testhilfe: gleich in der Galerie starten
        if std::env::var_os("FOTOVIEWER_GALLERY").is_some() {
            app.mode = Mode::Gallery;
        }
        app
    }

    /// Zeigt `path` sofort an und liest den Ordner im Hintergrund ein.
    fn set_start(&mut self, path: PathBuf, request: bool) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        self.groups = vec![Group { stem, files: vec![path.clone()] }];
        self.index = 0;
        self.variant = 0;
        self.folder_loaded = false;
        self.mode = Mode::Single;
        self.reset_view();
        self.editor.discard();
        self.thumbs.clear();
        self.thumb_requested.clear();
        self.loader.clear_thumbs();
        self.dir = path.parent().map(Path::to_path_buf);
        self.video.reset_autoplay();
        if let Some(d) = &self.dir {
            self.loader.scan_folder(d.clone());
        }
        if request {
            self.last_jobs.clear();
        }
    }

    fn current(&self) -> Option<&Path> {
        let g = self.groups.get(self.index)?;
        Some(&g.files[self.variant.min(g.files.len() - 1)])
    }

    fn reset_view(&mut self) {
        self.zoom = None;
        self.pan = Vec2::ZERO;
        self.editor.cancel_crop();
    }

    fn status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), Instant::now(), error));
    }

    fn has_edit(&self) -> bool {
        self.editor.has_changes()
    }

    /// Ergebnisse der Bearbeitung abholen (fertige Schritte, Speichern).
    fn poll_editor(&mut self, ctx: &egui::Context) {
        for ev in self.editor.poll(ctx) {
            match ev {
                fotoedit::Event::Edited => {
                    self.zoom = None;
                    self.pan = Vec2::ZERO;
                }
                fotoedit::Event::Saved { dest, overwritten } => {
                    let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    // auch bei „Speichern unter“ auf eine vorhandene Datei: alte Bilder vergessen
                    self.textures.remove(&dest);
                    self.forget_thumbs(&dest);
                    if overwritten {
                        self.status(tr!("Gespeichert: {name}", name), false);
                    } else {
                        self.status(tr!("Kopie gespeichert: {name}", name), false);
                        if let Some(d) = &self.dir {
                            self.loader.scan_folder(d.clone());
                        }
                    }
                    self.info.remove(&dest);
                }
                fotoedit::Event::Error(e) => self.status(e, true),
            }
        }
    }

    /// Navigation mit Rückfrage bei ungespeicherten Änderungen.
    fn request(&mut self, after: After) {
        if self.has_edit() {
            self.save_dialog = Some(after);
        } else {
            self.perform(after);
        }
    }

    fn perform(&mut self, after: After) {
        match after {
            After::Nothing => {}
            After::Go(i) => {
                if !self.groups.is_empty() {
                    let i = i.min(self.groups.len() - 1);
                    if i != self.index || self.editor.edited() {
                        self.index = i;
                        self.variant = 0;
                        self.editor.discard();
                        self.reset_view();
                    }
                }
            }
            After::Variant(v) => {
                self.variant = v;
                self.editor.discard();
                self.reset_view();
            }
            After::Gallery => {
                self.editor.discard();
                self.mode = Mode::Gallery;
                self.gallery_sel = self.index;
                self.gallery_scroll_to = true;
            }
            After::Quit => {
                self.editor.discard();
                self.save_dialog = None;
                // erneutes Schließen ohne Rückfrage
                std::process::exit(0);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Nachrichten der Hintergrund-Threads
    // -----------------------------------------------------------------------

    fn keep_set(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(c) = self.current() {
            v.push(c.to_path_buf());
        }
        if self.mode == Mode::Single {
            for d in [1isize, -1, 2] {
                let i = self.index as isize + d;
                if i >= 0 && (i as usize) < self.groups.len() {
                    v.push(self.groups[i as usize].primary().to_path_buf());
                }
            }
        }
        v
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Folder { dir, groups } => {
                    if Some(&dir) != self.dir.as_ref() {
                        continue;
                    }
                    let cur = self.current().map(Path::to_path_buf);
                    let mut groups = groups;
                    let found = cur.as_ref().and_then(|c| groups.iter().enumerate().find_map(|(i, g)| g.position(c).map(|v| (i, v))));
                    match found {
                        Some((i, v)) => {
                            self.index = i;
                            self.variant = v;
                        }
                        None if !self.folder_loaded && !self.groups.is_empty() => {
                            // Startdatei mit unbekannter Endung: vorne einreihen
                            groups.insert(0, self.groups[0].clone());
                            self.index = 0;
                        }
                        None => self.index = self.index.min(groups.len().saturating_sub(1)),
                    }
                    self.groups = groups;
                    self.folder_loaded = true;
                    if self.mode == Mode::Gallery {
                        self.gallery_sel = self.gallery_sel.min(self.groups.len().saturating_sub(1));
                    }
                }
                Msg::Image { path, image, full, orig_size } => {
                    if !self.keep_set().contains(&path) {
                        continue;
                    }
                    if !full && self.textures.get(&path).is_some_and(|t| t.full) {
                        continue;
                    }
                    if !self.first_image_logged {
                        self.timing(if full { "Bild (voll)" } else { "Vorschau" });
                        self.first_image_logged = full;
                    }
                    let handle = ctx.load_texture(path.to_string_lossy(), image, tex_options());
                    self.textures.insert(path, Tex { handle, full, orig: orig_size });
                }
                Msg::ImageError { path, error } => {
                    self.errors.insert(path, error);
                }
                Msg::VideoInfo { path, info } => {
                    self.video_info.insert(path, info);
                }
                Msg::Thumb { path, image } => {
                    let tex = image.map(|i| ctx.load_texture(format!("t:{}", path.display()), i, tex_options()));
                    self.thumbs.insert(path, tex);
                }
                Msg::Status { text, error } => {
                    self.status(text, error);
                    if error {
                        if let Some(d) = &self.dir {
                            self.loader.scan_folder(d.clone());
                        }
                    }
                }
            }
        }
    }

    fn forget_thumbs(&mut self, path: &Path) {
        self.thumbs.retain(|k, _| !k.as_path().eq(path));
        self.thumb_requested.remove(path);
        for g in &self.groups {
            if g.files.iter().any(|f| f == path) {
                self.thumbs.remove(g.primary());
                self.thumb_requested.remove(g.primary());
            }
        }
    }

    /// Fordert aktuelles Bild + Nachbarn an und gibt nicht mehr benötigte Texturen frei.
    fn schedule_images(&mut self) {
        let keep = self.keep_set();
        self.textures.retain(|k, _| keep.contains(k));
        self.errors.retain(|k, _| keep.contains(k));
        let mut jobs = Vec::new();
        for (i, p) in keep.iter().enumerate() {
            if self.errors.contains_key(p) {
                continue;
            }
            match self.textures.get(p) {
                Some(t) if t.full => {}
                Some(_) => jobs.push(Job::Full(p.clone())),
                None => {
                    if i == 0 {
                        jobs.push(Job::Preview(p.clone()));
                    }
                    jobs.push(Job::Full(p.clone()));
                }
            }
        }
        if jobs != self.last_jobs {
            self.loader.want_images(jobs.clone());
            self.last_jobs = jobs;
        }
    }

    fn info_for(&mut self, path: &Path) -> &Info {
        if !self.info.contains_key(path) {
            let m = fotocore::meta::read(path, fotocore::group::is_video(path));
            let mut parts = Vec::new();
            if let Some(t) = m.taken {
                parts.push(t.format(tr!("%d.%m.%Y %H:%M:%S")).to_string());
            }
            let cam = fotocore::meta::camera_name(m.make.trim(), m.model.trim());
            if !cam.is_empty() {
                parts.push(cam);
            }
            if !m.lens.is_empty() {
                parts.push(m.lens.clone());
            }
            if !m.iso.is_empty() {
                parts.push(format!("ISO {}", m.iso));
            }
            if let Ok(md) = std::fs::metadata(path) {
                parts.push(fotocore::size_text(md.len()));
            }
            self.info.insert(path.to_path_buf(), Info { line: parts.join("  ·  ") });
        }
        &self.info[path]
    }

    // -----------------------------------------------------------------------
    // Aktionen
    // -----------------------------------------------------------------------

    fn delete(&mut self, whole_group: bool) {
        let idx = if self.mode == Mode::Gallery { self.gallery_sel } else { self.index };
        let Some(g) = self.groups.get(idx).cloned() else { return };
        let files: Vec<PathBuf> = if whole_group || self.mode == Mode::Gallery {
            g.files.clone()
        } else {
            vec![self.current().unwrap().to_path_buf()]
        };
        let remaining: Vec<PathBuf> = g.files.iter().filter(|f| !files.contains(f)).cloned().collect();
        let mut list = files.clone();
        for f in &files {
            list.extend(fotocore::group::sidecars(f, remaining.is_empty()));
        }
        list.sort();
        list.dedup();
        self.release_video(&files);
        for f in &files {
            self.forget_thumbs(f);
            self.textures.remove(f);
        }
        self.editor.discard();
        if remaining.is_empty() {
            self.groups.remove(idx);
            if self.index > idx || self.index >= self.groups.len() {
                self.index = self.index.saturating_sub(1).min(self.groups.len().saturating_sub(1));
            }
            self.gallery_sel = self.gallery_sel.min(self.groups.len().saturating_sub(1));
        } else {
            self.groups[idx].files = remaining;
        }
        self.variant = 0;
        self.reset_view();
        let n = list.len();
        let names = files.iter().map(|f| ext_label(f)).collect::<Vec<_>>().join("+");
        let loader = self.loader.clone();
        std::thread::spawn(move || match shell::trash(&list) {
            Ok(()) => {
                for f in &files {
                    let (t, s) = fotocore::preview::preview_paths(f);
                    let _ = std::fs::remove_file(t);
                    let _ = std::fs::remove_file(s);
                }
                let extra = if n > files.len() { format!(" + {} Sidecar(s)", n - files.len()) } else { String::new() };
                loader.send(Msg::Status { text: tr!("In den Papierkorb verschoben: {names}{extra}", names, extra), error: false });
            }
            Err(e) => loader.send(Msg::Status { text: tr!("Löschen fehlgeschlagen: {e}", e = format!("{e:#}")), error: true }),
        });
    }

    fn print(&mut self) {
        if self.current_is_video() {
            return;
        }
        let Some(g) = self.groups.get(self.index) else { return };
        let cur = self.current().unwrap().to_path_buf();
        let mut candidates = vec![cur.clone()];
        candidates.extend(g.files.iter().filter(|f| **f != cur).cloned());
        let mut last_err = None;
        for c in candidates {
            match shell::print(&c) {
                Ok(()) => {
                    if self.has_edit() {
                        self.status(tr!("Gedruckt wird die gespeicherte Datei, nicht die ungespeicherte Bearbeitung."), false);
                    }
                    return;
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            self.status(tr!("Drucken nicht möglich: {e}", e = format!("{e:#}")), true);
        }
    }

    fn start_edit(&mut self, op: Op, label: String) {
        let Some(cur) = self.current().map(Path::to_path_buf) else { return };
        self.editor.start_op(&cur, op, label);
    }

    fn save(&mut self, overwrite: bool) {
        if let Err(e) = self.editor.save(overwrite) {
            self.status(e, true);
        }
    }

    fn open_dialog(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title(tr!("Bild oder Video öffnen"));
        let images: Vec<&str> = fotocore::group::all_extensions().collect();
        let videos: Vec<&str> = fotocore::group::video_extensions().collect();
        let all: Vec<&str> = images.iter().chain(&videos).copied().collect();
        dlg = dlg.add_filter(tr!("Bilder und Videos"), &all).add_filter(tr!("Bilder"), &images).add_filter(tr!("Videos"), &videos);
        if let Some(d) = &self.dir {
            dlg = dlg.set_directory(d);
        }
        let picked = {
            let _front = fotocore::os::dialog_in_front();
            dlg.pick_file()
        };
        if let Some(p) = picked {
            self.set_start(p, true);
        }
    }

    fn displayed(&self) -> Option<(&TextureHandle, [usize; 2])> {
        if self.current_is_video() {
            return None;
        }
        if let Some(t) = self.editor.texture() {
            return Some(t);
        }
        let cur = self.current()?;
        self.textures.get(cur).map(|t| (&t.handle, t.orig))
    }

    /// Ist das angezeigte Bild die volle Auflösung (nicht nur Vorschau)?
    fn displayed_full(&self) -> bool {
        if self.editor.texture().is_some() {
            return true;
        }
        self.current().and_then(|c| self.textures.get(c)).is_some_and(|t| t.full)
    }

    // -----------------------------------------------------------------------
    // Tastatur
    // -----------------------------------------------------------------------

    fn keys(&mut self, ctx: &egui::Context) {
        let k = |m: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(m, key));
        let none = Modifiers::NONE;
        let shift = Modifiers::SHIFT;
        let ctrl = Modifiers::COMMAND;

        if k(none, Key::F1) {
            self.help.open_tab(fotocore::help_window::Tab::Shortcuts);
        }
        if k(none, Key::F11) {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        }
        if k(ctrl, Key::O) {
            self.open_dialog();
        }
        self.window_keys(ctx);
        if self.groups.is_empty() {
            if k(none, Key::Escape) && !self.leave_special_view(ctx) {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            return;
        }
        let n = self.groups.len();

        if self.mode == Mode::Gallery {
            let cols = self.gallery_cols.max(1);
            let page = cols * self.gallery_rows_visible.max(1);
            let mut sel = self.gallery_sel as isize;
            if k(none, Key::ArrowRight) {
                sel += 1;
            }
            if k(none, Key::ArrowLeft) {
                sel -= 1;
            }
            if k(none, Key::ArrowDown) {
                sel += cols as isize;
            }
            if k(none, Key::ArrowUp) {
                sel -= cols as isize;
            }
            if k(none, Key::PageDown) {
                sel += page as isize;
            }
            if k(none, Key::PageUp) {
                sel -= page as isize;
            }
            if k(none, Key::Home) {
                sel = 0;
            }
            if k(none, Key::End) {
                sel = n as isize - 1;
            }
            let sel = sel.clamp(0, n as isize - 1) as usize;
            if sel != self.gallery_sel {
                self.gallery_sel = sel;
                self.gallery_scroll_to = true;
            }
            if k(ctrl, Key::Enter) {
                let path = self.groups[self.gallery_sel].primary().to_path_buf();
                self.open_new_window(&path);
            }
            if k(none, Key::Enter) || k(none, Key::G) {
                self.open_single(self.gallery_sel);
            }
            if k(none, Key::Delete) {
                self.delete(true);
            }
            if k(none, Key::Plus) || k(none, Key::Equals) {
                self.thumb_size = (self.thumb_size * 1.2).min(400.0);
            }
            if k(none, Key::Minus) {
                self.thumb_size = (self.thumb_size / 1.2).max(80.0);
            }
            if k(none, Key::Escape) && !self.leave_special_view(ctx) {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            self.rating_keys(ctx);
            return;
        }

        // Einzelbild
        if self.editor.cropping() {
            if let (Some(cur), Some(size)) = (self.current().map(Path::to_path_buf), self.displayed().map(|(_, s)| s)) {
                self.editor.keys(ctx, &cur, size);
            } else {
                self.editor.cancel_crop();
            }
            return;
        }
        if self.current_is_video() {
            if k(none, Key::Space) {
                self.play_toggle(ctx);
            }
            if k(none, Key::M) {
                self.set_audio(self.video.volume, !self.video.muted);
            }
            if k(none, Key::L) {
                self.set_repeat(!self.video.repeat);
            }
            if k(none, Key::Period) {
                self.next_frame();
            }
            if k(shift, Key::S) {
                self.save_frame();
            }
        }
        if k(none, Key::ArrowRight) || k(none, Key::ArrowDown) || k(none, Key::PageDown) || k(none, Key::Space) {
            if self.index + 1 < n {
                self.request(After::Go(self.index + 1));
            }
        }
        if k(none, Key::ArrowLeft) || k(none, Key::ArrowUp) || k(none, Key::PageUp) || k(none, Key::Backspace) {
            if self.index > 0 {
                self.request(After::Go(self.index - 1));
            }
        }
        if k(none, Key::Home) {
            self.request(After::Go(0));
        }
        if k(none, Key::End) {
            self.request(After::Go(n - 1));
        }
        let files = self.groups[self.index].files.len();
        if files > 1 {
            if k(shift, Key::Tab) {
                self.request(After::Variant((self.variant + files - 1) % files));
            } else if k(none, Key::Tab) || k(none, Key::R) {
                self.request(After::Variant((self.variant + 1) % files));
            }
        } else {
            k(none, Key::Tab);
        }
        if k(none, Key::Escape) && !self.leave_special_view(ctx) {
            self.request(After::Gallery);
        }
        if k(ctrl, Key::Enter)
            && let Some(cur) = self.current().map(Path::to_path_buf)
        {
            self.open_new_window(&cur);
        }
        if k(none, Key::G) || k(none, Key::Enter) {
            self.request(After::Gallery);
        }
        if k(none, Key::F) {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        }
        if k(shift, Key::Delete) {
            self.delete(false);
        } else if k(none, Key::Delete) {
            self.delete(true);
        }
        if k(ctrl, Key::P) {
            self.print();
        }
        if k(ctrl, Key::S) && self.editor.has_changes() {
            self.save_dialog = Some(After::Nothing);
        }
        if k(ctrl, Key::R) {
            self.open_resize();
        }
        if k(none, Key::C) {
            self.start_crop();
        }
        if k(none, Key::I) {
            self.show_info = !self.show_info;
        }
        self.rating_keys(ctx);
        if self.current_is_video() {
            if k(ctrl, Key::Num0) {
                self.video.reset_zoom();
            }
            if k(none, Key::Plus) || k(none, Key::Equals) {
                self.video.zoom_by(1.25);
            }
            if k(none, Key::Minus) {
                self.video.zoom_by(0.8);
            }
            return;
        }
        if k(ctrl, Key::Num0) {
            self.zoom = None;
            self.pan = Vec2::ZERO;
        }
        if k(ctrl, Key::Num1) {
            self.zoom = Some(1.0 / ctx.pixels_per_point());
        }
        if k(none, Key::Plus) || k(none, Key::Equals) {
            self.zoom_by(ctx, 1.25, None);
        }
        if k(none, Key::Minus) {
            self.zoom_by(ctx, 0.8, None);
        }
    }

    fn open_single(&mut self, i: usize) {
        self.mode = Mode::Single;
        if i != self.index {
            self.index = i;
            self.variant = 0;
            self.reset_view();
        }
    }

    fn open_resize(&mut self) {
        if self.current_is_video() {
            return;
        }
        if let Some((_, size)) = self.displayed() {
            let orig = [size[0] as u32, size[1] as u32];
            self.editor.cancel_crop();
            self.resize = Some(ResizeDlg { orig, w: orig[0], h: orig[1], keep: true });
        }
    }

    fn start_crop(&mut self) {
        if self.displayed().is_some() && !self.editor.busy() {
            self.zoom = None;
            self.pan = Vec2::ZERO;
            self.editor.start_crop();
        }
    }

    /// Ausrichtungswinkel setzen (Testhaken).
    fn set_crop_angle(&mut self, angle: f32) {
        if let Some((_, size)) = self.displayed() {
            self.editor.set_angle(angle, size);
        }
    }

    /// Spiegeln (horizontal = links/rechts).
    pub(super) fn flip(&mut self, horizontal: bool) {
        if self.displayed().is_none() {
            return;
        }
        if let Some(cur) = self.current().map(Path::to_path_buf) {
            self.editor.flip(&cur, horizontal);
        }
    }

    /// Beschädigte Stelle reparieren (Versatz und Farbstich, siehe `fotoedit::repair`).
    /// Öffnet das Fenster mit Standard- und erweiterter Reparatur.
    pub(super) fn repair(&mut self, ctx: &egui::Context) {
        if let Some(cur) = self.current().map(Path::to_path_buf) {
            let labels = self.labels_of(self.index).unwrap_or_default();
            self.repair = Some(fotoedit::RepairWindow::open(ctx, vec![cur]).with_labels(vec![labels]));
        }
    }

    /// Reparaturfenster zeichnen; Gespeichertes neu laden und als Aktivität festhalten.
    fn ui_repair(&mut self, ctx: &egui::Context) {
        let Some(w) = &mut self.repair else { return };
        w.show(ctx, fotoedit::Colors { accent: crate::theme::ACCENT, line: crate::theme::GOLD });
        let events = w.take_events();
        if !w.is_open() {
            self.repair = None;
        }
        for ev in events {
            let (dest, overwritten, backup) = match ev {
                fotoedit::RepairEvent::Saved { dest, overwritten, backup } => (dest, overwritten, backup),
                fotoedit::RepairEvent::Labels { path, labels } => {
                    if let Some(i) = self.groups.iter().position(|g| g.files.contains(&path)) {
                        self.rate_at(i, |l| *l = labels);
                    }
                    continue;
                }
            };
            let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            self.textures.remove(&dest);
            self.forget_thumbs(&dest);
            self.info.remove(&dest);
            let label = if overwritten { tr!("Repariert: {name}", name) } else { tr!("Repariert als Kopie: {name}", name) };
            self.status(label.clone(), false);
            if !overwritten && let Some(d) = &self.dir {
                self.loader.scan_folder(d.clone());
            }
            let folder = dest.parent().map(PathBuf::from).unwrap_or_default();
            let stem = dest.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let mut rec = fotocore::activity::Record::new(fotocore::activity::FOTOVIEWER, fotocore::activity::Kind::Edit, label);
            rec.items.push(fotocore::activity::Item::new(&folder, &stem, Some(&dest)));
            rec.undo = Some(fotocore::activity::Undo::FileEdited { file: dest, backup });
            // Library in eigenem Thread öffnen (kann bei einer Sperre kurz dauern)
            std::thread::spawn(move || fotocore::activity::record_default(&rec));
        }
    }

    fn zoom_by(&mut self, ctx: &egui::Context, factor: f32, at: Option<Pos2>) {
        let Some(view) = self.view_rect else { return };
        let Some((_, size)) = self.displayed() else { return };
        let fit = fit_scale(view, size, ctx.pixels_per_point());
        let scale = self.zoom.unwrap_or(fit);
        let new = (scale * factor).clamp(fit.min(0.05), 32.0);
        let p = at.unwrap_or(view.center());
        let c = view.center() + self.pan;
        let off = (p - c) / scale;
        let c2 = p - off * new;
        self.pan = c2 - view.center();
        self.zoom = if (new - fit).abs() < 1e-4 || new < fit { None } else { Some(new) };
        if self.zoom.is_none() {
            self.pan = Vec2::ZERO;
        }
    }
}

impl App {
    /// Testhilfe: Bildschirmfotos des Fensters zu festen Zeitpunkten, danach beenden.
    fn take_screenshots(&mut self, ctx: &egui::Context) {
        let Some((base, times)) = &mut self.screenshots else { return };
        let t = self.started.elapsed().as_secs_f32();
        ctx.request_repaint_after(Duration::from_millis(100));
        let Some(&next) = times.first() else { return };
        if t < next {
            return;
        }
        let n = times.len();
        times.remove(0);
        let file = base.with_file_name(format!("{}_{:.0}s.png", base.file_stem().unwrap_or_default().to_string_lossy(), next));
        let last = n == 1;
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            let [w, h] = img.resolution();
            let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
            if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, rgba) {
                let _ = buf.save(&file);
            }
            if last {
                std::process::exit(0);
            }
        })));
    }

    /// `FOTOVIEWER_TIMING=<datei>`: Startzeiten protokollieren.
    fn timing(&self, what: &str) {
        if let Some(p) = std::env::var_os("FOTOVIEWER_TIMING") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{what}: {:?}", self.started.elapsed());
            }
        }
    }
}

/// `FOTOVIEWER_SCREENSHOT=<datei.png>`, `FOTOVIEWER_SCREENSHOT_AT=2,6` (Sekunden nach Start).
/// Dazu passend: `FOTOVIEWER_TEST_CROP=<grad>` (Zuschneiden), `FOTOVIEWER_TEST_FLIP=h|v` (Spiegeln),
/// `FOTOVIEWER_TEST_SETTINGS=1` (Menü „Einstellungen“ mit der Sprachauswahl nach 1 s offen),
/// `FOTOVIEWER_GALLERY=1` (Galerie), `FOTO_LANG=de|en` (Sprache der Oberfläche).
fn screenshot_plan() -> Option<(PathBuf, Vec<f32>)> {
    let base = PathBuf::from(std::env::var_os("FOTOVIEWER_SCREENSHOT")?);
    let at = std::env::var("FOTOVIEWER_SCREENSHOT_AT").unwrap_or_else(|_| "3".into());
    let mut times: Vec<f32> = at.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    times.sort_by(f32::total_cmp);
    Some((base, times))
}

fn fit_scale(view: Rect, size: [usize; 2], ppp: f32) -> f32 {
    (view.width() / size[0] as f32).min(view.height() / size[1] as f32).min(1.0 / ppp)
}

/// Bewertung einer einzelnen Datei aus `<stem>.xmp` bzw. `<datei>.xmp`.
#[cfg(test)]
fn read_labels(path: &Path) -> Option<fotocore::xmp::Labels> {
    let ext = path.extension()?.to_string_lossy().to_string();
    fotocore::rating::read(path.parent()?, &path.file_stem()?.to_string_lossy(), &[ext])
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [BG.r() as f32 / 255.0, BG.g() as f32 / 255.0, BG.b() as f32 / 255.0, 1.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        let ctx = ui.ctx().clone();
        // Sprache in einem anderen Programm umgestellt? (alle 2 s geprüft)
        if fotocore::i18n::poll() {
            ctx.request_repaint();
        }
        if self.title.is_empty() {
            self.timing("erster Frame");
        }
        self.handle_messages(&ctx);
        self.pump_mcp(&ctx);
        // Zurück im Fenster: Bewertungen neu lesen (könnten in fotoLib geändert worden sein)
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused {
            self.ratings.clear();
        }
        self.was_focused = focused;

        // Dateien per Drag & Drop
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if let Some(p) = dropped.into_iter().next() {
            self.set_start(p, true);
        }

        if ctx.input(|i| i.viewport().close_requested()) && self.has_edit() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.save_dialog = Some(After::Quit);
        }

        let modal = self.save_dialog.is_some() || self.resize.is_some() || self.welcome || self.repair.is_some();
        // Hilfe offen: F1 schließt sie, andere Tasten gehen nicht ans Bild
        if self.help.open {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
                self.help.open = false;
            }
        } else if !modal {
            self.keys(&ctx);
        }
        self.schedule_images();
        self.poll_editor(&ctx);
        self.ui_repair(&ctx);
        if self.test_crop.is_some() && self.displayed().is_some() && self.started.elapsed() > Duration::from_secs(2) {
            let a = self.test_crop.take().unwrap_or(0.0);
            self.start_crop();
            self.set_crop_angle(a);
        }
        if self.test_flip.is_some() && self.displayed().is_some() && self.started.elapsed() > Duration::from_secs(1) {
            let h = self.test_flip.take().unwrap_or(true);
            self.flip(h);
        }
        self.sync_video(&ctx);

        // Fenstertitel
        let title = match self.current() {
            Some(p) => format!("{} – fotoViewer", p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()),
            None => "fotoViewer".to_string(),
        };
        let title = fotocore::testmode::title(&title);
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        // Hinweisleiste im Testmodus (`--fresh`), auch im Vollbild
        fotocore::ui_kit::test_mode_banner(ui);
        if !self.fullscreen && !self.minimal {
            egui::Panel::top("bar").frame(crate::theme::bar_frame()).show_separator_line(false).show(ui, |ui| {
                ui.add_space(2.0);
                match self.mode {
                    Mode::Single => self.top_bar_single(ui),
                    Mode::Gallery => self.top_bar_gallery(ui),
                }
                ui.add_space(2.0);
            });
        }
        if self.mode == Mode::Single && (self.editor.edited() || self.editor.cropping()) {
            egui::Panel::top("editbar").frame(crate::theme::bar_frame()).show_separator_line(false).show(ui, |ui| {
                ui.add_space(2.0);
                self.edit_bar(ui);
                ui.add_space(2.0);
            });
        }

        egui::CentralPanel::no_frame().frame(egui::Frame::NONE.fill(BG)).show(ui, |ui| {
            if self.groups.is_empty() {
                self.empty_view(ui);
            } else {
                match self.mode {
                    Mode::Single => self.single_view(ui),
                    Mode::Gallery => self.gallery_view(ui),
                }
            }
            self.status_overlay(ui);
        });

        self.dialogs(&ctx);
        self.welcome_dialog(&ctx);
        self.help_window(&ctx);
        self.resize_edges(&ctx);
        self.take_screenshots(&ctx);

    }
}
