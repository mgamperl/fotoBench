//! Fenster: Sync-Popup (gesteuert über stdin/stdout) und Einstellungen.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, ViewportCommand};

use crate::config::{Config, DeletePolicy};
use crate::ipc::{CardChoice, FromUi, ToUi};
use fotocore::meta::Meta;
use fotocore::naming::{self, Values};
use crate::system::{self, format_bytes};
use fotocore::{tr, trn};

pub(crate) fn app_icon() -> egui::IconData {
    egui::IconData { rgba: crate::icon::rgba(None), width: crate::icon::SIZE, height: crate::icon::SIZE }
}

/// Fensterhöhe `want` (logische Punkte), höchstens so hoch wie der freie Bildschirmbereich
/// (ohne Taskleiste, mit etwas Rand), damit kein Fenster über den Rand ragt.
pub(crate) fn fit_height(want: f32) -> f32 {
    let (_, top, _, bottom) = system::work_area();
    let avail = (bottom - top) as f32 / dpi_scale() - 40.0;
    if avail > 300.0 { want.min(avail) } else { want }
}

/// Fensterbreite `want`, höchstens so breit wie der freie Bildschirmbereich (wie [`fit_height`]).
pub(crate) fn fit_width(want: f32) -> f32 {
    let (left, _, right, _) = system::work_area();
    let avail = (right - left) as f32 / dpi_scale() - 40.0;
    if avail > 400.0 { want.min(avail) } else { want }
}

#[cfg(not(windows))]
fn dpi_scale() -> f32 {
    1.0
}

#[cfg(windows)]
fn dpi_scale() -> f32 {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

// ---------------------------------------------------------------------------
// Sync-Popup
// ---------------------------------------------------------------------------

enum State {
    Waiting,
    AskCard { drive: String, files: usize, bytes: u64, name: String, policy: DeletePolicy, auto_eject: bool, setup: CardSetup },
    AskEvent { card: String, files: usize, bytes: u64, suggestions: Vec<String>, text: String, deadline: Option<Instant>, focus_set: bool },
    Progress { phase: String, index: usize, count: usize, bytes_done: u64, bytes_total: u64, current: String, dest: String, cancel_sent: bool, started: Instant },
    AskDelete { count: usize, bytes: u64, failed: usize, can_remember: bool, remember: bool },
    Done(DoneView),
}

/// Auswerfen im Abschluss-Fenster.
enum Eject {
    /// nur als Knopf angeboten
    Offer,
    /// für die Karte eingestellt: wirft zu diesem Zeitpunkt aus, einmalig abwählbar
    Auto(Instant),
    Running(Receiver<Result<(), String>>),
    Ejected,
    Failed(String),
}

/// Abschluss-Fenster: Ergebnis, Schließen, offen lassen, SD-Karte auswerfen.
struct DoneView {
    title: String,
    lines: Vec<String>,
    ok: bool,
    drive: String,
    /// Seriennummer der synchronisierten Karte, damit nie eine andere ausgeworfen wird
    serial: Option<u32>,
    eject: Eject,
    close_at: Option<Instant>,
    /// „offen lassen“ gewählt: auch nach dem Auswerfen nicht von selbst schließen
    keep_open: bool,
    /// Schließen angeklickt, während das automatische Auswerfen noch ausstand
    closing: bool,
}

impl DoneView {
    const WAIT: Duration = Duration::from_secs(12);

    fn new(title: String, lines: Vec<String>, ok: bool, drive: String, auto_eject: bool) -> DoneView {
        let at = Instant::now() + Self::WAIT;
        DoneView {
            title,
            lines,
            ok,
            serial: crate::card::volume_serial(&drive),
            drive,
            eject: if auto_eject { Eject::Auto(at) } else { Eject::Offer },
            // beim automatischen Auswerfen schließt das Fenster erst danach
            close_at: (ok && !auto_eject).then_some(at),
            keep_open: false,
            closing: false,
        }
    }

    fn start_eject(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let (drive, serial, ctx) = (self.drive.clone(), self.serial, ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::card::eject(&drive, serial));
            ctx.request_repaint();
        });
        self.eject = Eject::Running(rx);
        self.close_at = None;
    }

    fn ejected(&mut self, r: Result<(), String>) {
        match r {
            Ok(()) => {
                self.eject = Eject::Ejected;
                // kurz stehen lassen: man soll sehen, dass die Karte entnommen werden kann
                let secs = if self.closing { 3 } else { 6 };
                self.close_at = (self.closing || !self.keep_open).then(|| Instant::now() + Duration::from_secs(secs));
            }
            Err(e) => {
                self.eject = Eject::Failed(e);
                self.close_at = None;
                self.closing = false;
            }
        }
    }

    /// „Diesmal nicht auswerfen“: gilt nur für diesen Sync, die Einstellung der Karte bleibt.
    fn cancel_auto(&mut self) {
        self.eject = Eject::Offer;
        self.close_at = (!self.keep_open).then(|| Instant::now() + Self::WAIT);
    }

    /// Schließen (Knopf oder ×). `false`: vorher noch auswerfen, das Fenster schließt danach.
    fn close(&mut self, ctx: &egui::Context) -> bool {
        match self.eject {
            Eject::Auto(_) => {
                self.closing = true;
                self.start_eject(ctx);
                false
            }
            Eject::Running(_) => {
                self.closing = true;
                false
            }
            _ => true,
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if let Eject::Running(rx) = &self.eject {
            match rx.try_recv() {
                Ok(r) => self.ejected(r),
                Err(mpsc::TryRecvError::Disconnected) => self.ejected(Err(tr!("unbekannter Fehler").to_string())),
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(250)),
            }
        }
        if let Eject::Auto(at) = self.eject
            && at <= Instant::now()
        {
            self.start_eject(&ctx);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.close(&ctx) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }

        let color = if self.ok { crate::style::OK } else { crate::style::WARN };
        ui.label(RichText::new(self.title.as_str()).heading().color(color));
        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
            for l in &self.lines {
                ui.label(l.as_str());
            }
        });
        let secs_left = |t: Instant| t.saturating_duration_since(Instant::now()).as_secs() + 1;
        let mut start = false;
        let mut cancel = false;
        match &self.eject {
            Eject::Offer => {}
            Eject::Auto(at) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr!("SD-Karte wird in {s} s automatisch ausgeworfen", s = secs_left(*at)));
                    cancel = ui
                        .button(tr!("Diesmal nicht auswerfen"))
                        .on_hover_text(tr!("Gilt nur für dieses Mal; die Einstellung der Karte bleibt"))
                        .clicked();
                });
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            Eject::Running(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("SD-Karte wird ausgeworfen …"));
                });
            }
            Eject::Ejected => {
                ui.colored_label(crate::style::OK, tr!("SD-Karte ausgeworfen – du kannst sie jetzt entnehmen."));
            }
            Eject::Failed(e) => {
                ui.colored_label(crate::style::WARN, tr!("SD-Karte nicht ausgeworfen: {e}", e));
            }
        }
        ui.horizontal_wrapped(|ui| {
            let running = matches!(self.eject, Eject::Running(_));
            if ui.add_enabled(!running, egui::Button::new(tr!("Schließen"))).clicked() && self.close(&ctx) {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            let text = match self.eject {
                // Laufwerk unbekannt (alter Dienst): nichts anbieten
                Eject::Offer if self.drive.is_empty() => None,
                Eject::Offer => Some(tr!("SD-Karte auswerfen")),
                Eject::Auto(_) => Some(tr!("Jetzt auswerfen")),
                Eject::Failed(_) => Some(tr!("Erneut auswerfen")),
                Eject::Running(_) | Eject::Ejected => None,
            };
            if let Some(t) = text {
                start = ui.button(t).on_hover_text(tr!("Laufwerk {drive} sicher auswerfen", drive = &self.drive)).clicked();
            }
            if let Some(t) = self.close_at {
                if t <= Instant::now() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                ui.small(tr!("schließt in {s} s", s = secs_left(t)));
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            let auto = matches!(self.eject, Eject::Auto(_)) && !self.keep_open;
            if (self.close_at.is_some() || auto) && ui.small_button(tr!("offen lassen")).clicked() {
                self.keep_open = true;
                self.closing = false;
                self.close_at = None;
            }
        });
        if cancel {
            self.cancel_auto();
        } else if start && !matches!(self.eject, Eject::Running(_)) {
            self.start_eject(&ctx);
        }
    }
}

/// Zielordner und Namensschema, die bei einer unbekannten Karte vor dem Kopieren geprüft werden.
struct CardSetup {
    photo_folder: String,
    video_folder: String,
    file_name: String,
    sample: Option<(Meta, String, String)>, // (Metadaten, Originalname ohne Endung, Endung)
    error: Option<String>,
}

impl CardSetup {
    fn load(sample_file: &str) -> CardSetup {
        let cfg = Config::load().unwrap_or_default();
        let sample = (!sample_file.is_empty()).then(|| {
            let p = std::path::Path::new(sample_file);
            let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            let video = cfg.kind_of(&ext).map(|k| matches!(k, crate::config::FileKind::Video)).unwrap_or(false);
            let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            (fotocore::meta::read(p, video), stem, ext)
        });
        CardSetup { photo_folder: cfg.photo_folder, video_folder: cfg.video_folder, file_name: cfg.file_name, sample, error: None }
    }

    fn preview(&self, event: &str, video: bool) -> Result<String, String> {
        let cfg = Config::load().unwrap_or_default();
        let pats = naming::compile_patterns(&cfg.remove_patterns)?;
        let fallback = (Meta::default(), "DSCF0001".to_string(), if video { "MOV" } else { "RAF" }.to_string());
        let (meta, orig, ext) = self.sample.as_ref().filter(|_| !video).unwrap_or(&fallback);
        let taken = meta.taken.or_else(|| chrono::NaiveDate::from_ymd_opt(2026, 12, 6).and_then(|d| d.and_hms_opt(21, 59, 34)));
        let name = naming::clean_name(orig, &pats);
        let v = Values { taken, name: &name, orig, ext, meta, event, card: tr!("Karte") };
        let folder = naming::render(if video { &self.video_folder } else { &self.photo_folder }, &v)?;
        let file = naming::render(&self.file_name, &v)?;
        Ok(format!("{}\\{file}.{ext}", naming::tidy_path(&folder)))
    }

    /// Prüft und speichert die Vorlagen. `false` bei Fehler (wird angezeigt).
    fn save(&mut self) -> bool {
        if let Err(e) = self.preview("Test", false).and_then(|_| self.preview("", true)) {
            self.error = Some(tr!("Vorlage ungültig: {e}", e));
            return false;
        }
        let (p, v, f) = (self.photo_folder.clone(), self.video_folder.clone(), self.file_name.clone());
        match Config::update(|c| {
            c.photo_folder = p;
            c.video_folder = v;
            c.file_name = f;
        }) {
            Ok(_) => true,
            Err(e) => {
                self.error = Some(tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}")));
                false
            }
        }
    }
}

struct SyncPopup {
    rx: Receiver<Option<ToUi>>,
    state: State,
    disconnected: bool,
    /// Aktuelle Fenstergröße (logische Pixel); wird je nach Zustand angepasst.
    size: (f32, f32),
    /// Frames, in denen die Position noch nachjustiert wird (nach Größenänderung).
    place_frames: u32,
}

impl State {
    /// Fenstergröße je Zustand: Fortschritt nur klein in der Ecke.
    fn size(&self) -> (f32, f32) {
        match self {
            State::Waiting | State::Progress { .. } => (440.0, 80.0),
            State::AskCard { .. } => (580.0, 460.0),
            State::AskEvent { .. } => (460.0, 290.0),
            State::AskDelete { .. } => (460.0, 190.0),
            State::Done(_) => (460.0, 250.0),
        }
    }
}

/// Fensterposition unten rechts über der Taskleiste (logische Pixel, inkl. Titelleiste).
/// `w`/`h` sind die Außenmaße des Fensters (inkl. Rahmen und Titelleiste).
fn corner_pos(w: f32, h: f32) -> egui::Pos2 {
    let (_, _, right, bottom) = system::work_area();
    let s = dpi_scale();
    egui::pos2(right as f32 / s - w - 12.0, bottom as f32 / s - h - 12.0)
}

/// Kürzt den Ordner von vorne („…\\20261114\\“), bis Ordner + Dateiname in `max_w` passen.
/// Der Dateiname bleibt immer vollständig.
fn dest_line(ui: &mut egui::Ui, dest: &str, avail: f32) {
    let path = std::path::Path::new(dest);
    let file = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let folder = path.parent().map(|p| format!("{}\\", p.display())).unwrap_or_default();
    let font = egui::TextStyle::Small.resolve(ui.style());
    let color = ui.visuals().weak_text_color();
    let width = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), color).size().x;
    let max_w = avail - width(&file) - 4.0;
    let mut shown = folder.clone();
    let parts: Vec<&str> = folder.trim_end_matches('\\').split('\\').collect();
    let mut skip = 1;
    while width(&shown) > max_w && skip < parts.len() {
        shown = format!("…\\{}\\", parts[skip..].join("\\"));
        skip += 1;
    }
    if width(&shown) > max_w {
        shown = "…\\".into();
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(RichText::new(shown).small().color(color)).on_hover_text(dest);
        ui.label(RichText::new(file).small().strong());
    });
}

fn reply(msg: &FromUi) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(msg).unwrap());
    let _ = out.flush();
}

pub fn run_sync_popup() -> eframe::Result {
    let (w, h) = State::Waiting.size();
    let pos = corner_pos(w + 16.0, h + 40.0); // grobe Schätzung, wird nach dem Öffnen exakt korrigiert
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title("fotoSync"))
            .with_inner_size([w, h])
            .with_position(pos)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_always_on_top()
            .with_active(true)
            .with_icon(app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "fotoSync",
        options,
        Box::new(|cc| {
            crate::style::apply_colors(&cc.egui_ctx);
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    match serde_json::from_str::<ToUi>(&line) {
                        Ok(msg) => {
                            let _ = tx.send(Some(msg));
                            ctx.request_repaint();
                        }
                        Err(e) => log::warn!("Ungültige Nachricht {line:?}: {e}"),
                    }
                }
                let _ = tx.send(None);
                ctx.request_repaint();
            });
            Ok(Box::new(SyncPopup { rx, state: State::Waiting, disconnected: false, size: State::Waiting.size(), place_frames: 10 }))
        }),
    )
}

impl SyncPopup {
    fn handle(&mut self, msg: ToUi) {
        self.state = match msg {
            ToUi::AskCard { drive, files, bytes, suggested_name, sample_file } => {
                State::AskCard { drive, files, bytes, name: suggested_name, policy: DeletePolicy::Ask, auto_eject: false, setup: CardSetup::load(&sample_file) }
            }
            ToUi::AskEvent { card, files, bytes, suggestions, timeout_secs } => State::AskEvent {
                card,
                files,
                bytes,
                suggestions,
                text: String::new(),
                deadline: Some(Instant::now() + Duration::from_secs(timeout_secs as u64)),
                focus_set: false,
            },
            ToUi::Progress { phase, index, count, bytes_done, bytes_total, current, dest } => {
                let (cancel_sent, started) = match &self.state {
                    State::Progress { cancel_sent, started, phase: p, .. } if *p == phase => (*cancel_sent, *started),
                    _ => (false, Instant::now()),
                };
                State::Progress { phase, index, count, bytes_done, bytes_total, current, dest, cancel_sent, started }
            }
            ToUi::AskDelete { count, bytes, failed, can_remember } => {
                State::AskDelete { count, bytes, failed, can_remember, remember: false }
            }
            ToUi::Done { title, lines, ok, drive, auto_eject } => State::Done(DoneView::new(title, lines, ok, drive, auto_eject)),
        };
    }
}

impl eframe::App for SyncPopup {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        crate::style::debug_shot(ui.ctx());
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Some(m) => self.handle(m),
                None => self.disconnected = true,
            }
        }
        let ctx = ui.ctx().clone();
        let mut size = self.state.size();
        if fotocore::testmode::active() {
            size.1 += 30.0; // Hinweisleiste „Testmodus“
        }
        if size != self.size {
            self.size = size;
            self.place_frames = 10;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(size.0, size.1)));
        }
        // Bei Screenshot-Hooks bleibt das Fenster außerhalb des Bildschirms
        if self.place_frames > 0 && fotocore::ui_kit::shot_hook_active() {
            self.place_frames = 0;
        }
        if self.place_frames > 0 {
            // Fenster exakt in die Ecke setzen: Außenmaße inkl. Titelleiste messen
            self.place_frames -= 1;
            let (outer, inner) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect));
            if let (Some(outer), Some(inner)) = (outer, inner) {
                let deco = outer.size() - inner.size();
                let want = corner_pos(size.0 + deco.x, size.1 + deco.y);
                if (outer.min - want).length() > 1.5 {
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(want));
                }
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.disconnected && !matches!(self.state, State::Done(_)) {
            // Dienst beendet oder Ablauf ohne Abschlussmeldung beendet
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        fotocore::ui_kit::test_mode_banner(ui);
        egui::CentralPanel::default().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            match &mut self.state {
                State::Waiting => {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.spinner();
                        ui.label(tr!("SD-Karte wird gelesen …"));
                    });
                }
                State::AskCard { drive, files, bytes, name, policy, auto_eject, setup } => {
                    ui.heading(tr!("Unbekannte SD-Karte"));
                    ui.label(trn!(*files, "Laufwerk {drive}: {n} Datei ({size})", "Laufwerk {drive}: {n} Dateien ({size})", drive, size = format_bytes(*bytes)));
                    egui::Grid::new("card").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label(tr!("Name:"));
                        ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                        ui.end_row();
                        ui.label(tr!("Nach dem Sync:"));
                        egui::ComboBox::from_id_salt("policy").selected_text(policy.label()).show_ui(ui, |ui| {
                            for p in DeletePolicy::ALL {
                                ui.selectable_value(policy, p, p.label());
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(auto_eject, tr!("SD-Karte danach automatisch auswerfen"))
                            .on_hover_text(tr!("Karte nach einem Sync ohne Fehler auswerfen. Das Abschluss-Fenster kündigt es an und lässt es einmalig abwählen."));
                        ui.end_row();
                        let w = ui.available_width();
                        ui.label(tr!("Ordner Fotos:"));
                        fotocore::ui_kit::placeholder_field(ui, "card-photo-folder", &mut setup.photo_folder, w);
                        ui.end_row();
                        ui.label(tr!("Ordner Videos:"));
                        fotocore::ui_kit::placeholder_field(ui, "card-video-folder", &mut setup.video_folder, w);
                        ui.end_row();
                        ui.label(tr!("Dateiname:"));
                        fotocore::ui_kit::placeholder_field(ui, "card-file-name", &mut setup.file_name, w);
                        ui.end_row();
                    });
                    ui.small(tr!("„{b}“ im Feld tippen zeigt alle Platzhalter mit Erklärung.", b = '{'));
                    for (video, ev) in [(false, ""), (false, tr!("Ereignis")), (true, "")] {
                        match setup.preview(ev, video) {
                            Ok(p) => ui.add(egui::Label::new(RichText::new(format!("→ {p}")).monospace().small()).truncate()),
                            Err(e) => ui.colored_label(crate::style::ERR, e),
                        };
                    }
                    if let Some(e) = &setup.error {
                        ui.colored_label(crate::style::ERR, e.as_str());
                    }
                    ui.add_space(4.0);
                    let mut choice = None;
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(tr!("Immer synchronisieren")).strong()).clicked() {
                            choice = Some(CardChoice::Always);
                        }
                        if ui.button(tr!("Nur dieses Mal")).clicked() {
                            choice = Some(CardChoice::Once);
                        }
                        if ui.button(tr!("Diesmal ignorieren")).clicked() {
                            choice = Some(CardChoice::Skip);
                        }
                        if ui.button(tr!("Immer ignorieren")).clicked() {
                            choice = Some(CardChoice::Never);
                        }
                    });
                    ui.small(tr!("„Immer …“ legt eine kleine versteckte Datei .fotosync-id auf der Karte ab."));
                    if let Some(c) = choice {
                        let syncs = matches!(c, CardChoice::Always | CardChoice::Once);
                        if !syncs || setup.save() {
                            reply(&FromUi::Card { choice: c, name: name.clone(), delete_policy: *policy, auto_eject: *auto_eject });
                            if syncs {
                                self.state = State::Waiting;
                            } else {
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                    }
                }
                State::AskEvent { card, files, bytes, suggestions, text, deadline, focus_set } => {
                    ui.heading(trn!(*files, "{card}: {n} Datei ({size})", "{card}: {n} Dateien ({size})", card, size = format_bytes(*bytes)));
                    ui.label(tr!("Ereignis (optional):"));
                    let resp = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY).hint_text(tr!("z. B. Weihnachtsmarkt")));
                    if !*focus_set {
                        resp.request_focus();
                        *focus_set = true;
                    }
                    if resp.changed() || resp.clicked() {
                        *deadline = None;
                    }
                    let mut submit = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    // Autovervollständigung
                    let q = text.trim().to_lowercase();
                    let matches: Vec<String> = suggestions
                        .iter()
                        .filter(|s| q.is_empty() || s.to_lowercase().contains(&q))
                        .filter(|s| !s.eq_ignore_ascii_case(text.trim()))
                        .take(5)
                        .cloned()
                        .collect();
                    if !matches.is_empty() {
                        let mut picked = None;
                        let mut forget: Option<String> = None;
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for m in &matches {
                                // × rechts nimmt das Ereignis aus den Vorschlägen
                                ui.horizontal(|ui| {
                                    let x_w = ui.spacing().interact_size.y + ui.spacing().item_spacing.x;
                                    let w = (ui.available_width() - x_w).max(0.0);
                                    if ui.add_sized([w, ui.spacing().interact_size.y], egui::Button::selectable(false, m.as_str())).clicked() {
                                        picked = Some(m.clone());
                                    }
                                    if ui.small_button("×").on_hover_text(tr!("Aus den Vorschlägen entfernen (Ordner und Fotos bleiben unverändert)")).clicked() {
                                        forget = Some(m.clone());
                                    }
                                });
                            }
                        });
                        if let Some(f) = forget {
                            suggestions.retain(|s| !s.eq_ignore_ascii_case(&f));
                            reply(&FromUi::ForgetEvent { event: f });
                            *deadline = None;
                            resp.request_focus();
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Tab)) && !q.is_empty() {
                            picked = Some(matches[0].clone());
                        }
                        if let Some(p) = picked {
                            *text = p;
                            *deadline = None;
                            resp.request_focus();
                        }
                    } else if !q.is_empty() {
                        ui.small(tr!("Neues Ereignis wird angelegt."));
                    }

                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(tr!("Sync starten")).strong()).clicked() {
                            submit = true;
                        }
                        if ui.button(tr!("Ohne Ereignis")).clicked() {
                            text.clear();
                            submit = true;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() {
                            reply(&FromUi::Cancel);
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                    if let Some(d) = *deadline {
                        let left = d.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            text.clear();
                            submit = true;
                        } else {
                            ui.small(tr!("Sync startet in {s} s ohne Ereignis …", s = left.as_secs() + 1));
                            ctx.request_repaint_after(Duration::from_millis(250));
                        }
                    }
                    if submit {
                        let ev = text.trim().to_string();
                        reply(&FromUi::Event { event: if ev.is_empty() { None } else { Some(ev) } });
                        self.state = State::Waiting;
                    }
                }
                State::Progress { phase, index, count, bytes_done, bytes_total, current, dest, cancel_sent, started } => {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let frac = if *bytes_total > 0 { *bytes_done as f32 / *bytes_total as f32 } else { 0.0 };
                    let secs = started.elapsed().as_secs_f64();
                    let rate = if secs > 1.0 { *bytes_done as f64 / secs } else { 0.0 };
                    // `phase` ist ein Schlüssel (siehe daemon) – erst hier übersetzen
                    let shown = fotocore::i18n::t(phase.as_str());
                    let mut info = format!(
                        "{shown} {} / {count} · {} / {}",
                        (*index + 1).min(*count),
                        format_bytes(*bytes_done),
                        format_bytes(*bytes_total)
                    );
                    if rate > 0.0 {
                        let rest = (*bytes_total - (*bytes_done).min(*bytes_total)) as f64 / rate;
                        info.push_str(&format!(" · {}/s · {}", format_bytes(rate as u64), fmt_duration(rest)));
                    }
                    // feste Breite = Innenbreite des Fensters, damit nichts übersteht
                    let w = ui.max_rect().width();
                    ui.allocate_ui_with_layout(egui::vec2(w, 18.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if phase == "Kopiere" {
                            if *cancel_sent {
                                ui.small(tr!("bricht ab …"));
                            } else if ui.small_button(tr!("Abbrechen")).on_hover_text(tr!("Sync abbrechen – nichts wird gelöscht")).clicked() {
                                reply(&FromUi::Cancel);
                                *cancel_sent = true;
                            }
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(info).small()).truncate());
                        });
                    });
                    ui.add(egui::ProgressBar::new(frac).show_percentage().desired_width(w).desired_height(14.0));
                    if dest.is_empty() {
                        ui.small(current.as_str());
                    } else {
                        dest_line(ui, dest, w);
                    }
                    let _ = current;
                }
                State::AskDelete { count, bytes, failed, can_remember, remember } => {
                    ui.heading(tr!("Sync erfolgreich verifiziert"));
                    ui.label(trn!(
                        *count,
                        "{n} Datei ({size}) ist sicher kopiert und Byte für Byte geprüft.",
                        "{n} Dateien ({size}) sind sicher kopiert und Byte für Byte geprüft.",
                        size = format_bytes(*bytes)
                    ));
                    if *failed > 0 {
                        ui.colored_label(crate::style::WARN, trn!(*failed, "{n} Datei konnte nicht kopiert werden und bleibt auf der Karte.", "{n} Dateien konnten nicht kopiert werden und bleiben auf der Karte."));
                    }
                    ui.label(tr!("Sollen die gesicherten Dateien von der Karte gelöscht werden?"));
                    if *can_remember {
                        ui.checkbox(remember, tr!("Für diese Karte merken"));
                    }
                    let remember = *remember;
                    let mut answer = None;
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new(tr!("Von Karte löschen")).strong()).clicked() {
                            answer = Some(true);
                        } else if ui.button(tr!("Auf Karte behalten")).clicked() {
                            answer = Some(false);
                        }
                    });
                    if let Some(delete) = answer {
                        reply(&FromUi::Delete { delete, remember });
                        self.state = State::Waiting;
                    }
                }
                State::Done(d) => d.ui(ui),
            }
        });
    }
}

fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(auto: bool) -> DoneView {
        // kein echtes Laufwerk: ein Auswerfen schlägt fehl, ohne etwas anzufassen
        let drive = std::env::temp_dir().join("fotosync-keine-karte").to_string_lossy().to_string();
        DoneView::new("X-T5: Sync abgeschlossen".into(), vec!["12 Dateien kopiert und verifiziert".into(); 3], true, drive, auto)
    }

    /// Zeichnet das Abschluss-Fenster ohne Bildschirm; liefert die gebrauchte Größe.
    fn draw(v: &mut DoneView) -> egui::Vec2 {
        let ctx = egui::Context::default();
        crate::style::apply_colors(&ctx);
        let (w, h) = (460.0, 250.0);
        let mut used = egui::Vec2::ZERO;
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    v.ui(ui);
                    used = ui.min_rect().max.to_vec2();
                });
            });
            out.textures_delta.clear();
        }
        used
    }

    #[test]
    fn done_view_fits_window() {
        let mut failed = view(false);
        failed.ejected(Err("Die Karte wird noch von einem anderen Programm benutzt.".into()));
        let mut ejected = view(true);
        ejected.ejected(Ok(()));
        for mut v in [view(false), view(true), failed, ejected] {
            let used = draw(&mut v);
            assert!(used.x <= 460.0 && used.y <= 250.0, "zu groß: {used:?}");
        }
    }

    /// Nach einem Programmtausch schickt der noch laufende alte Dienst die Meldung ohne Laufwerk.
    #[test]
    fn done_message_of_older_service() {
        let m: ToUi = serde_json::from_str(r#"{"type":"done","title":"t","lines":[],"ok":true}"#).unwrap();
        assert!(matches!(m, ToUi::Done { ref drive, auto_eject: false, .. } if drive.is_empty()));
    }

    #[test]
    fn auto_eject_can_be_cancelled_once() {
        let mut v = view(true);
        assert!(matches!(v.eject, Eject::Auto(_)) && v.close_at.is_none());
        v.cancel_auto();
        assert!(matches!(v.eject, Eject::Offer) && v.close_at.is_some());
        // danach schließt das Fenster normal, ohne auszuwerfen
        assert!(v.close(&egui::Context::default()));
    }

    #[test]
    fn closing_early_still_ejects() {
        let mut v = view(true);
        assert!(!v.close(&egui::Context::default()));
        assert!(matches!(v.eject, Eject::Running(_)));
        v.ejected(Ok(()));
        assert!(v.close_at.is_some());
    }

    #[test]
    fn failure_keeps_window_open() {
        let mut v = view(true);
        v.ejected(Err("x".into()));
        assert!(matches!(v.eject, Eject::Failed(_)) && v.close_at.is_none());
        // „offen lassen“ gilt auch nach dem Auswerfen
        let mut v = view(true);
        v.keep_open = true;
        v.ejected(Ok(()));
        assert!(v.close_at.is_none());
    }
}
