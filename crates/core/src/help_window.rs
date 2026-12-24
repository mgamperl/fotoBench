//! Gemeinsames Hilfefenster von fotoLib, fotoSync und fotoViewer mit drei Reitern:
//!
//! * **Tastenkürzel** – vom Programm übergebene Gruppen (fotoSync hat keine, dann fehlt der Reiter)
//! * **Handbuch** – die eingebetteten HTML-Seiten, im Programm gezeichnet ([`crate::help_doc`]),
//!   mit Kapitelliste, Verweisen zwischen den Seiten, Bildern und „Im Browser öffnen“
//! * **Versionen** – installierte Version, Stand der Update-Prüfung und die Versionshinweise
//!   aller Releases (von GitHub, ohne Internet aus dem eingebetteten `CHANGELOG.md`). Neuere
//!   Versionen lassen sich gezielt installieren; das erledigt fotoSync ([`update::Request`]).
//!
//! [`HelpWindow::show`] zeichnet es als verschiebbares Fenster, [`HelpWindow::ui`] in eine
//! vorhandene Fläche (fotoSync öffnet es als eigenes Programmfenster).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::{Align, Color32, ColorImage, Id, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions, Vec2};

use crate::help::{self, Page};
use crate::help_doc::{self, Block, Doc, Span};
use crate::theme::{color, font, radius, signal, space};
use crate::update::{self, Release, Request, Status, Version};
use crate::{tr, trn};

const fn c(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// Reiter des Hilfefensters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Shortcuts,
    Manual,
    Versions,
}

/// Gruppe von Tastenkürzeln: Überschrift und Zeilen aus (Tasten, Beschreibung).
pub type ShortcutGroup<'a> = (&'a str, &'a [(&'a [&'a str], &'a str)]);

enum Fetch {
    Idle,
    Loading,
    Done(Result<Vec<Release>, String>),
}

enum Img {
    /// Größe bekannt, noch nicht geladen
    Size([usize; 2]),
    Tex(TextureHandle),
    Missing,
}

/// Zustand des Hilfefensters (je Programm einmal).
pub struct HelpWindow {
    pub open: bool,
    pub tab: Tab,
    /// Startseite des Programms (z. B. `fotosync.html`)
    home: &'static str,
    /// angezeigte Seite (deutscher Dateiname; die englische Fassung wird davon abgeleitet)
    page: String,
    doc: Option<(String, Doc)>,
    scroll_to: Option<String>,
    scroll_top: bool,
    images: HashMap<String, Img>,
    releases: Arc<Mutex<Fetch>>,
    status: Status,
    status_at: f64,
    requested: Option<String>,
    message: Option<String>,
    /// Knopf „Einführung erneut zeigen“ in der Reiterleiste anbieten (fotoLib, fotoSync)
    pub intro_button: bool,
    /// Der Knopf wurde angeklickt; das Programm setzt den Merker zurück und zeigt die Einführung
    pub intro_clicked: bool,
}

impl HelpWindow {
    pub fn new(home: Page) -> HelpWindow {
        HelpWindow {
            open: false,
            tab: Tab::Manual,
            home: home.file(),
            page: home.file().to_string(),
            doc: None,
            scroll_to: None,
            scroll_top: false,
            images: HashMap::new(),
            releases: Arc::new(Mutex::new(Fetch::Idle)),
            status: Status::default(),
            status_at: -10.0,
            requested: None,
            message: None,
            intro_button: false,
            intro_clicked: false,
        }
    }

    /// Öffnen (bzw. bei offenem Fenster auf den Reiter wechseln).
    pub fn open_tab(&mut self, tab: Tab) {
        self.open = true;
        self.tab = tab;
    }

    /// Als verschiebbares, größenveränderbares Fenster zeichnen (nur wenn offen).
    pub fn show(&mut self, ctx: &egui::Context, shortcuts: &[ShortcutGroup], footer: &[&str]) {
        if !self.open {
            return;
        }
        let screen = ctx.content_rect();
        let size = Vec2::new(960.0_f32.min(screen.width() - 40.0), 720.0_f32.min(screen.height() - 40.0));
        let mut open = true;
        egui::Window::new(tr!("Hilfe"))
            .id(Id::unique("fotocore-help-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(size)
            .min_width(560.0)
            .min_height(380.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .constrain(true)
            .show(ctx, |ui| self.ui(ui, shortcuts, footer));
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !ctx.egui_wants_keyboard_input();
        if !open || esc {
            self.open = false;
        }
    }

    /// Inhalt (Reiterleiste und Reiter) in die Fläche `ui` zeichnen.
    pub fn ui(&mut self, ui: &mut egui::Ui, shortcuts: &[ShortcutGroup], footer: &[&str]) {
        if shortcuts.is_empty() && self.tab == Tab::Shortcuts {
            self.tab = Tab::Manual;
        }
        ui.horizontal(|ui| {
            let mut tab = |ui: &mut egui::Ui, t: Tab, label: &str| {
                let on = self.tab == t;
                let text = RichText::new(label).size(font::BODY + 1.0);
                if ui.selectable_label(on, if on { text.strong() } else { text }).clicked() {
                    self.tab = t;
                }
            };
            if !shortcuts.is_empty() {
                tab(ui, Tab::Shortcuts, tr!("Tastenkürzel"));
            }
            tab(ui, Tab::Manual, tr!("Handbuch"));
            tab(ui, Tab::Versions, tr!("Versionen und Updates"));
            if self.intro_button {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(tr!("Einführung erneut zeigen")).on_hover_text(tr!("Überblick und Einrichtung von Sync, Backup und Library-Ordner")).clicked() {
                        self.intro_clicked = true;
                    }
                });
            }
        });
        ui.separator();
        match self.tab {
            Tab::Shortcuts => shortcuts_ui(ui, shortcuts, footer),
            Tab::Manual => self.manual_ui(ui),
            Tab::Versions => self.versions_ui(ui),
        }
    }

    // ---------------------------------------------------------------------------------------
    // Handbuch
    // ---------------------------------------------------------------------------------------

    fn manual_ui(&mut self, ui: &mut egui::Ui) {
        let file = help::localized_file(&self.page);
        if self.doc.as_ref().is_none_or(|(f, _)| *f != file) {
            let html = help::file_data(&file).map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_default();
            self.doc = Some((file.clone(), help_doc::parse(&html)));
            self.scroll_top = true;
        }
        // Seitenwahl und Browser
        let mut go: Option<String> = None;
        ui.horizontal(|ui| {
            for (f, label) in [
                ("index.html", tr!("Überblick")),
                ("fotorating.html", "fotoLib"),
                ("fotoviewer.html", "fotoViewer"),
                ("fotosync.html", "fotoSync"),
                ("fujisims.html", "fujiSims"),
            ] {
                let on = self.page == f;
                let mut text = RichText::new(label);
                if f == self.home {
                    text = text.strong();
                }
                if ui.selectable_label(on, text).clicked() && !on {
                    go = Some(f.to_string());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(tr!("Im Browser öffnen")).on_hover_text(tr!("Dieselbe Seite mit allen Bildern im Standardbrowser")).clicked()
                    && let Err(e) = help::open_file(&file)
                {
                    self.message = Some(tr!("Hilfe öffnen: {e}", e = format!("{e:#}")));
                }
            });
        });
        if let Some(m) = &self.message {
            ui.colored_label(c(signal::REJECT), m);
        }
        ui.add_space(space::XS);
        let Some((_, doc)) = self.doc.take() else { return };
        let mut link: Option<String> = None;
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            // Kapitel
            ui.allocate_ui_with_layout(Vec2::new(190.0, height), Layout::top_down(Align::Min), |ui| {
                egui::ScrollArea::vertical().id_salt("help-toc").auto_shrink([false, false]).show(ui, |ui| {
                    ui.label(RichText::new(tr!("Kapitel")).size(font::CAPTION).color(c(color::TEXT_MUTED)));
                    for (href, text) in &doc.toc {
                        if ui.add(egui::Button::new(RichText::new(text)).frame(false).wrap()).clicked() {
                            link = Some(href.clone());
                        }
                    }
                });
            });
            ui.separator();
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), height), Layout::top_down(Align::Min), |ui| {
                let mut area = egui::ScrollArea::vertical().id_salt("help-page").auto_shrink([false, false]);
                if self.scroll_top {
                    area = area.vertical_scroll_offset(0.0);
                    self.scroll_top = false;
                }
                area.show(ui, |ui| {
                    ui.set_max_width((ui.available_width() - space::M).max(200.0));
                    if let Some(l) = self.render_doc(ui, &doc, &file) {
                        link = Some(l);
                    }
                    ui.add_space(space::XL);
                });
            });
        });
        self.doc = Some((file.clone(), doc));
        if let Some(l) = go {
            self.goto_page(&l, None);
        }
        if let Some(l) = link {
            self.follow(ui.ctx(), &file, &l);
        }
    }

    fn goto_page(&mut self, page: &str, anchor: Option<String>) {
        if self.page != page {
            self.page = page.to_string();
            self.doc = None;
        }
        self.scroll_to = anchor;
        if self.scroll_to.is_none() {
            self.scroll_top = true;
        }
    }

    /// Verweis aus der Seite `from` (Datei mit Sprachordner) folgen.
    fn follow(&mut self, ctx: &egui::Context, from: &str, href: &str) {
        if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
            ctx.open_url(egui::OpenUrl::new_tab(href));
            return;
        }
        let (path, anchor) = match href.split_once('#') {
            Some((p, a)) => (p, Some(a.to_string())),
            None => (href, None),
        };
        if path.is_empty() {
            self.scroll_to = anchor;
            return;
        }
        let full = help_doc::resolve(from, path);
        let base = full.strip_prefix("en/").unwrap_or(&full).to_string();
        if base.ends_with(".html") {
            self.goto_page(&base, anchor);
        }
    }

    /// Seite zeichnen; gibt einen angeklickten Verweis zurück.
    fn render_doc(&mut self, ui: &mut egui::Ui, doc: &Doc, file: &str) -> Option<String> {
        let mut link = None;
        let width = ui.available_width();
        let mut decoded = false;
        for b in &doc.blocks {
            let (resp, id) = match b {
                Block::Heading { level, id, spans } => {
                    ui.add_space(if *level <= 2 { space::L } else { space::M });
                    let size = match level {
                        1 => font::TITLE + 6.0,
                        2 => font::TITLE + 1.0,
                        _ => font::BODY + 2.0,
                    };
                    let r = spans_ui(ui, spans, Some(size), &mut link);
                    ui.add_space(space::XS);
                    (Some(r), id.as_deref())
                }
                Block::Para { id, spans, tip } => {
                    let r = if *tip {
                        egui::Frame::new()
                            .fill(c(color::SURFACE))
                            .stroke(Stroke::new(1.0, c(color::BORDER)))
                            .corner_radius(radius::MEDIUM as u8)
                            .inner_margin(Margin::same(space::S as i8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                spans_ui(ui, spans, None, &mut link)
                            })
                            .response
                    } else {
                        spans_ui(ui, spans, None, &mut link)
                    };
                    ui.add_space(space::S);
                    (Some(r), id.as_deref())
                }
                Block::Item { depth, marker, spans } => {
                    ui.horizontal_top(|ui| {
                        ui.add_space(space::M + *depth as f32 * 18.0);
                        ui.label(RichText::new(marker).color(c(color::TEXT_MUTED)));
                        ui.vertical(|ui| spans_ui(ui, spans, None, &mut link));
                    });
                    ui.add_space(2.0);
                    (None, None)
                }
                Block::Table { rows } => {
                    let cols = rows.iter().map(|r| r.1.len()).max().unwrap_or(1).max(1);
                    let col_w = ((width - space::M * 2.0) / cols as f32).max(80.0);
                    egui::Grid::new(ui.scope_id().with(("help-table", rows.len(), rows.first().map(|r| help_doc::plain(&r.1.concat())))))
                        .striped(true)
                        .num_columns(cols)
                        .spacing([space::M, space::XS])
                        .show(ui, |ui| {
                            for (head, cells) in rows {
                                for cell in cells {
                                    ui.vertical(|ui| {
                                        ui.set_max_width(col_w);
                                        if *head {
                                            let strong: Vec<Span> = cell.iter().map(|s| Span { bold: true, ..s.clone() }).collect();
                                            spans_ui(ui, &strong, None, &mut link);
                                        } else {
                                            spans_ui(ui, cell, None, &mut link);
                                        }
                                    });
                                }
                                ui.end_row();
                            }
                        });
                    ui.add_space(space::M);
                    (None, None)
                }
                Block::Image { src } => {
                    let path = help_doc::resolve(file, src);
                    self.image_ui(ui, &path, width, &mut decoded);
                    (None, None)
                }
                Block::Caption(spans) => {
                    let muted: Vec<Span> = spans.to_vec();
                    ui.scope(|ui| {
                        ui.visuals_mut().override_text_color = Some(c(color::TEXT_MUTED));
                        spans_ui(ui, &muted, Some(font::CAPTION), &mut link);
                    });
                    ui.add_space(space::M);
                    (None, None)
                }
                Block::Pre(text) => {
                    ui.label(RichText::new(text).monospace());
                    ui.add_space(space::S);
                    (None, None)
                }
            };
            if let (Some(r), Some(id)) = (resp, id)
                && self.scroll_to.as_deref() == Some(id)
            {
                r.scroll_to_me(Some(Align::TOP));
                self.scroll_to = None;
            }
        }
        // Anker nicht gefunden: nicht ewig suchen
        self.scroll_to = None;
        link
    }

    /// Bild aus der eingebetteten Hilfe; geladen wird erst, wenn es sichtbar ist (höchstens eins je Bild).
    fn image_ui(&mut self, ui: &mut egui::Ui, path: &str, width: f32, decoded: &mut bool) {
        let entry = self.images.entry(path.to_string()).or_insert_with(|| match help::file_data(path).and_then(image_size) {
            Some(s) => Img::Size(s),
            None => Img::Missing,
        });
        let dims = match entry {
            Img::Size(s) => *s,
            Img::Tex(t) => t.resolution(),
            Img::Missing => return,
        };
        let w = width.min(820.0).min(dims[0] as f32);
        let size = Vec2::new(w, w * dims[1] as f32 / dims[0].max(1) as f32);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        if let Img::Size(_) = entry
            && ui.is_rect_visible(rect)
            && !*decoded
        {
            *decoded = true;
            *entry = match help::file_data(path).and_then(decode_image) {
                Some(img) => Img::Tex(ui.ctx().load_texture(format!("help:{path}"), img, TextureOptions::LINEAR)),
                None => Img::Missing,
            };
            ui.ctx().request_repaint();
        }
        match entry {
            Img::Tex(t) => {
                ui.painter().image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, c(color::BORDER)), egui::StrokeKind::Inside);
            }
            _ => {
                ui.painter().rect_filled(rect, 2.0, c(color::SURFACE));
            }
        }
        ui.add_space(space::XS);
    }

    // ---------------------------------------------------------------------------------------
    // Versionen
    // ---------------------------------------------------------------------------------------

    fn versions_ui(&mut self, ui: &mut egui::Ui) {
        let now = ui.input(|i| i.time);
        if now - self.status_at > 2.0 {
            self.status = Status::load();
            self.status_at = now;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
        let cfg = crate::sync_config::Config::load().unwrap_or_default();
        let repo = update::repo(&cfg.update_repo);
        self.start_fetch(repo.clone());
        let current = Version::current();

        // Kopf: installierte Version und Stand der Prüfung
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Installiert: fotoBench {v}", v = update::VERSION)).size(font::TITLE).strong());
        });
        let st = &self.status;
        if let Some(v) = st.restart_needed() {
            ui.colored_label(c(signal::INFO), tr!("Version {v} ist installiert. Dieses Fenster läuft noch mit {old} – zum Wechseln das Programm neu starten.", v, old = update::VERSION));
        } else if !st.activity.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(crate::i18n::t(&st.activity));
            });
        } else if let Some(v) = st.newer_available() {
            ui.colored_label(c(signal::INFO), tr!("Version {v} ist verfügbar.", v));
        } else if st.checked_at > 0 && st.error.is_empty() && repo.is_some() {
            ui.label(RichText::new(tr!("Aktuell (zuletzt geprüft {time})", time = fmt_time(st.checked_at))).color(c(color::TEXT_MUTED)));
        }
        if !st.error.is_empty() {
            ui.colored_label(c(signal::REJECT), &st.error);
        }
        if repo.is_none() {
            ui.label(RichText::new(tr!("Selbst gebautes Programm: keine Updates. Die Versionshinweise stammen aus dem Changelog dieser Version.")).color(c(color::TEXT_MUTED)));
        }
        ui.horizontal(|ui| {
            let idle = self.status.activity.is_empty();
            if repo.is_some()
                && ui
                    .add_enabled(idle, egui::Button::new(tr!("Nach Updates suchen")))
                    .on_hover_text(tr!("fotoSync fragt GitHub nach einer neuen Version (startet fotoSync, falls es nicht läuft)."))
                    .clicked()
            {
                send_request(Request::Check);
                *self.releases.lock().unwrap_or_else(|e| e.into_inner()) = Fetch::Idle;
            }
            if let Some(r) = &repo
                && ui.link(tr!("Alle Releases auf GitHub")).clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://github.com/{r}/releases")));
            }
        });
        if let Some(tag) = &self.requested {
            ui.colored_label(
                c(signal::INFO),
                tr!("Version {tag} angefordert: fotoSync lädt sie, prüft die Prüfsumme und installiert sie, sobald kein Sync und kein Backup läuft.", tag),
            );
        }
        ui.add_space(space::S);
        ui.separator();

        // Liste der Versionen: von GitHub, sonst aus dem Changelog
        let mut entries: Vec<(Version, String, String, Option<String>)> = Vec::new(); // (Version, Datum, Text, Tag zum Installieren)
        let mut fetch_note: Option<String> = None;
        match &*self.releases.lock().unwrap_or_else(|e| e.into_inner()) {
            Fetch::Done(Ok(list)) => {
                for r in list {
                    if let Some(v) = r.version() {
                        let date = r.published_at.as_deref().map(|d| d.chars().take(10).collect()).unwrap_or_default();
                        entries.push((v, date, r.body.clone().unwrap_or_default(), Some(r.tag_name.clone())));
                    }
                }
            }
            Fetch::Done(Err(e)) => fetch_note = Some(tr!("Versionsliste von GitHub nicht abrufbar ({e}) – gezeigt werden die Hinweise bis zur installierten Version.", e = e)),
            Fetch::Loading => fetch_note = Some(tr!("Lade Versionsliste von GitHub …").to_string()),
            Fetch::Idle => {}
        }
        // Changelog ergänzt, was GitHub nicht liefert (offline, selbst gebaut)
        for (v, date, text) in update::changelog() {
            if !entries.iter().any(|e| e.0 == v) {
                entries.push((v, date, text, None));
            }
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some(n) = fetch_note {
            ui.label(RichText::new(n).color(c(color::TEXT_MUTED)).size(font::CAPTION));
        }
        let mut install: Option<String> = None;
        egui::ScrollArea::vertical().id_salt("help-versions").auto_shrink([false, false]).show(ui, |ui| {
            for (i, (v, date, text, tag)) in entries.iter().enumerate() {
                let newer = *v > current;
                let installed = *v == current;
                let mut title = format!("fotoBench {v}");
                if !date.is_empty() {
                    title.push_str(&format!("  ·  {date}"));
                }
                let badge = if installed {
                    Some((tr!("installiert"), c(signal::PICK)))
                } else if newer {
                    Some((tr!("neu"), c(signal::INFO)))
                } else {
                    None
                };
                egui::Frame::new()
                    .fill(c(if installed || newer { color::SURFACE } else { color::PANEL }))
                    .stroke(Stroke::new(1.0, c(color::BORDER)))
                    .corner_radius(radius::MEDIUM as u8)
                    .inner_margin(Margin::same(space::M as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&title).strong().size(font::BODY + 1.0));
                            if let Some((b, col)) = badge {
                                ui.label(RichText::new(b).color(col).strong());
                            }
                            if newer
                                && let Some(tag) = tag
                                && repo.is_some()
                            {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let b = egui::Button::new(RichText::new(tr!("Auf {v} aktualisieren", v)).strong().color(Color32::WHITE)).fill(c(signal::INFO));
                                    if ui
                                        .add_enabled(self.status.activity.is_empty(), b)
                                        .on_hover_text(tr!("fotoSync lädt diese Version, prüft die Prüfsumme und installiert sie, sobald kein Sync und kein Backup läuft."))
                                        .clicked()
                                    {
                                        install = Some(tag.clone());
                                    }
                                });
                            }
                        });
                        let lines = update::note_lines(text);
                        let open = installed || newer || i < 3;
                        let body = |ui: &mut egui::Ui| {
                            for (head, line) in &lines {
                                if *head {
                                    ui.add_space(space::XS);
                                    ui.label(RichText::new(line).strong());
                                } else {
                                    ui.label(line);
                                }
                            }
                        };
                        if open {
                            body(ui);
                        } else {
                            egui::CollapsingHeader::new(trn!(lines.len(), "{n} Zeile", "{n} Zeilen"))
                                .id_salt(("help-version", v.to_string()))
                                .default_open(false)
                                .show(ui, body);
                        }
                    });
                ui.add_space(space::S);
            }
        });
        if let Some(tag) = install {
            send_request(Request::InstallVersion(tag.clone()));
            self.requested = Some(tag);
        }
    }

    /// Versionsliste einmal im Hintergrund von GitHub holen.
    fn start_fetch(&self, repo: Option<String>) {
        let mut f = self.releases.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*f, Fetch::Idle) {
            return;
        }
        let Some(repo) = repo else {
            *f = Fetch::Done(Ok(Vec::new()));
            return;
        };
        *f = Fetch::Loading;
        let slot = self.releases.clone();
        std::thread::spawn(move || {
            let r = update::list_releases(&update::UreqHttp::default(), &repo).map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Fetch::Done(r);
        });
    }
}

/// Anforderung an fotoSync schreiben und fotoSync starten, falls es nicht läuft.
fn send_request(r: Request) {
    if let Err(e) = update::request(r) {
        log::warn!("Update anfordern: {e}");
        return;
    }
    if !crate::relocate::running_programs().contains(&"fotoSync") {
        crate::relocate::start_fotosync();
    }
}

fn fmt_time(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(ts, 0).single().map(|t| t.format("%d.%m.%Y %H:%M").to_string()).unwrap_or_default()
}

/// Textstücke mit Auszeichnung umbrechend zeichnen; Klick auf einen Verweis landet in `link`.
fn spans_ui(ui: &mut egui::Ui, spans: &[Span], size: Option<f32>, link: &mut Option<String>) -> egui::Response {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        // Zeichen, die keine geladene Schrift kennt (z. B. ⇄ in fotoSync), weglassen statt als Kästchen zeigen
        let font = egui::FontId::proportional(size.unwrap_or(font::BODY));
        for s in spans {
            let text: String = ui.fonts_mut(|f| s.text.chars().filter(|ch| ch.is_whitespace() || f.has_glyph(&font, *ch)).collect());
            let text = if text.trim().is_empty() && !s.text.trim().is_empty() { s.text.clone() } else { text };
            let text = if size.is_some() { text.trim_start().to_string() } else { text };
            let mut t = RichText::new(&text);
            if let Some(sz) = size {
                t = t.size(sz).strong();
            }
            if s.bold {
                t = t.strong();
            }
            if s.italic {
                t = t.italics();
            }
            if s.code {
                t = t.code();
            }
            if s.kbd {
                t = RichText::new(format!(" {text} ")).monospace().background_color(c(color::SURFACE_ACTIVE)).color(c(color::TEXT));
            }
            match &s.link {
                Some(href) => {
                    if ui.link(t).on_hover_text(href).clicked() {
                        *link = Some(href.clone());
                    }
                }
                None => {
                    ui.label(t);
                }
            }
        }
    })
    .response
}

/// Reiter „Tastenkürzel“: Gruppen in zwei Spalten.
fn shortcuts_ui(ui: &mut egui::Ui, groups: &[ShortcutGroup], footer: &[&str]) {
    egui::ScrollArea::vertical().id_salt("help-keys").auto_shrink([false, false]).show(ui, |ui| {
        let half = groups.len().div_ceil(2);
        ui.columns(2, |cols| {
            for (ci, col) in cols.iter_mut().enumerate() {
                for (title, rows) in groups.iter().skip(ci * half).take(half) {
                    col.add_space(space::S);
                    col.label(RichText::new(title.to_uppercase()).size(font::SMALL).strong().color(c(crate::theme::accent::FOTORATING)));
                    col.add_space(space::XS);
                    egui::Grid::new(col.scope_id().with(*title)).num_columns(2).spacing([space::M, space::XS]).show(col, |ui| {
                        for (keys, text) in rows.iter() {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for k in keys.iter() {
                                    if *k == "–" {
                                        ui.label(RichText::new("–").color(c(color::TEXT_MUTED)));
                                    } else {
                                        keycap(ui, k);
                                    }
                                }
                            });
                            ui.label(*text);
                            ui.end_row();
                        }
                    });
                }
            }
        });
        if !footer.is_empty() {
            ui.add_space(space::M);
            ui.separator();
            for line in footer {
                ui.label(RichText::new(*line).size(font::CAPTION).color(c(color::TEXT_MUTED)));
            }
        }
    });
}

/// Taste als kleine Kappe.
fn keycap(ui: &mut egui::Ui, key: &str) {
    egui::Frame::new()
        .fill(c(color::SURFACE_HOVER))
        .stroke(Stroke::new(1.0, c(color::SURFACE_ACTIVE)))
        .corner_radius(radius::SMALL as u8 + 1)
        .inner_margin(Margin::symmetric(space::S as i8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(key).size(font::CAPTION).strong());
        });
}

/// Bildgröße aus dem Dateikopf (ohne zu dekodieren).
fn image_size(data: &[u8]) -> Option<[usize; 2]> {
    let r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let (w, h) = r.into_dimensions().ok()?;
    Some([w as usize, h as usize])
}

fn decode_image(data: &[u8]) -> Option<ColorImage> {
    let img = image::load_from_memory(data).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}
