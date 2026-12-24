//! Gemeinsame Bedienelemente der drei Programme (Feature `ui`): einheitliche Schriftgrößen,
//! verschiebbare Dialoge und eine einheitliche Darstellung für Verläufe und Protokolle.
//! Farben und Größen kommen aus [`crate::theme`].

use egui::{Align2, Color32, FontId, Id, LayerId, Order, RichText, Sense, Stroke, TextStyle, Vec2};

use crate::theme::{color, font, signal, space};
use crate::{i18n, tr};

mod placeholder;
pub use placeholder::{open_placeholder_list, placeholder_field, placeholder_table, remove_patterns_editor};

pub(crate) const fn c(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// Schriftgrößen aller Programme (Text, Knöpfe, Klein, Überschrift, Monospace).
/// `semibold`: Schrift für Überschriften, falls das Programm eine eigene Familie lädt.
pub fn apply_text_styles(ctx: &egui::Context, heading: Option<FontId>) {
    let heading = heading.unwrap_or(FontId::proportional(font::HEADING));
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(font::SMALL)),
            (TextStyle::Body, FontId::proportional(font::BODY)),
            (TextStyle::Button, FontId::proportional(font::BODY)),
            (TextStyle::Heading, heading.clone()),
            (TextStyle::Monospace, FontId::monospace(font::CAPTION)),
        ]
        .into();
    });
}

/// Dialog, der den Rest des Fensters sperrt (wie ein Modal) und sich am Griffbereich oben
/// (Rand und erste Zeile, siehe [`DRAG_STRIP`]) verschieben lässt. `resizable`: Größe mit der
/// Maus änderbar (dann füllt der Inhalt die gewählte Größe). Gibt das Ergebnis des Inhalts zurück.
pub fn dialog<R>(ctx: &egui::Context, id: &str, width: f32, resizable: bool, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let id = Id::unique(("fotodialog", id));
    let mut w = dialog_window(ctx, id).resizable(resizable);
    if resizable {
        w = w.default_width(width).min_width(320.0).min_height(160.0);
    } else {
        w = w.fixed_size(Vec2::new(width, 0.0)).resizable(false);
    }
    let mut out = None;
    w.show(ctx, |ui| {
        drag_strip(ui, id);
        if !resizable {
            ui.set_width(width);
        }
        out = Some(add(ui));
    });
    ctx.memory_mut(|m| m.set_modal_layer(LayerId::new(Order::Foreground, id)));
    out.expect("Dialog wurde nicht gezeichnet")
}

/// Höhe des Griffbereichs zum Verschieben eines Dialogs ab der Oberkante des Inhalts
/// (dazu kommt der Rand darüber). Typisch liegt dort die Überschrift.
pub const DRAG_STRIP: f32 = 28.0;

/// Gemeinsamer Rahmen von [`dialog`] und [`dialog_sized`]: abgedunkelter Hintergrund, Lage.
/// Das Fenster selbst ist nicht „überall ziehbar“ (egui-Vorgabe ohne Titelleiste): Ein Klick,
/// der ein Kästchen knapp verfehlt und dabei leicht wackelt, verschob sonst den ganzen Dialog.
/// Gezogen wird nur über [`drag_strip`]; die Lage merkt sich der Dialog selbst.
fn dialog_window(ctx: &egui::Context, id: Id) -> egui::Window<'static> {
    let screen = ctx.content_rect();
    // abgedunkelter Hintergrund (nur Malen – die Sperre macht die Modal-Ebene)
    ctx.layer_painter(LayerId::new(Order::Middle, id.with("scrim"))).rect_filled(screen, 0.0, Color32::from_black_alpha(110));
    let mut w = egui::Window::new("")
        .id(id)
        .title_bar(false)
        .collapsible(false)
        .movable(false)
        .order(Order::Foreground)
        .pivot(Align2::CENTER_CENTER)
        .default_pos(screen.center())
        .constrain(true)
        .frame(egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(16)));
    if let Some(pos) = ctx.data(|d| d.get_temp::<egui::Pos2>(id.with("pos"))) {
        w = w.current_pos(pos);
    }
    w
}

/// Griffbereich oben im Dialog: oberer Rand plus [`DRAG_STRIP`]. Wird vor dem Inhalt
/// angemeldet, damit Bedienelemente darin (Knöpfe, Text) Vorrang haben.
fn drag_strip(ui: &mut egui::Ui, id: Id) {
    let inner = ui.max_rect();
    let strip = egui::Rect::from_min_max(egui::pos2(inner.left() - 16.0, inner.top() - 16.0), egui::pos2(inner.right() + 16.0, inner.top() + DRAG_STRIP));
    let r = ui.interact(strip, id.with("griff"), Sense::drag());
    if r.hovered() || r.dragged() {
        ui.ctx().set_cursor_icon(if r.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
    }
    // kleiner Griff mittig im oberen Rand als Hinweis
    let g = egui::Rect::from_center_size(egui::pos2(strip.center().x, inner.top() - 8.0), Vec2::new(36.0, 4.0));
    let col = if r.hovered() || r.dragged() { c(color::TEXT_FAINT) } else { c(color::BORDER) };
    ui.painter().rect_filled(g, crate::theme::radius::PILL, col);
    let delta = r.drag_delta();
    if delta != Vec2::ZERO {
        let ctx = ui.ctx().clone();
        let start = ctx
            .data(|d| d.get_temp::<egui::Pos2>(id.with("pos")))
            .or_else(|| egui::AreaState::load(&ctx, id).and_then(|s| s.pivot_pos))
            .unwrap_or(ctx.content_rect().center());
        // Mitte im Bildschirm halten, damit der Griff erreichbar bleibt
        let pos = (start + delta).clamp(ctx.content_rect().min, ctx.content_rect().max);
        ctx.data_mut(|d| d.insert_temp(id.with("pos"), pos));
        ctx.request_repaint();
    }
}

/// Zustand eines Eintrags im Verlauf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Error,
    Info,
    Running,
}

impl Status {
    pub fn color(self) -> Color32 {
        match self {
            Status::Ok => c(signal::PICK),
            Status::Warn => c(signal::WARNING),
            Status::Error => c(signal::REJECT),
            Status::Info => c(color::TEXT_MUTED),
            Status::Running => c(signal::INFO),
        }
    }
}

/// Zelle einer Verlaufszeile.
#[derive(Debug, Clone, Default)]
pub struct Cell {
    pub text: String,
    pub color: Option<Color32>,
    pub tip: String,
}

impl Cell {
    pub fn new(text: impl Into<String>) -> Cell {
        Cell { text: text.into(), ..Default::default() }
    }
    pub fn color(mut self, c: Color32) -> Cell {
        self.color = Some(c);
        self
    }
    pub fn tip(mut self, t: impl Into<String>) -> Cell {
        self.tip = t.into();
        self
    }
}

impl From<String> for Cell {
    fn from(s: String) -> Cell {
        Cell::new(s)
    }
}
impl From<&str> for Cell {
    fn from(s: &str) -> Cell {
        Cell::new(s)
    }
}

/// Zeile im Verlauf: Zustand (farbiger Punkt), Zellen.
#[derive(Debug, Clone)]
pub struct Row {
    pub status: Status,
    pub cells: Vec<Cell>,
}

/// Einheitliche Verlaufstabelle (Sync-, Backup-Läufe …): Spaltenköpfe, Zeilen mit Statuspunkt,
/// ein Klick auf eine Zeile klappt darunter die Details auf (`details`). Breiten der Spalten
/// richten sich nach dem längsten Eintrag. Die Zeilen scrollen unter dem festen Kopf in der
/// restlichen Höhe der Fläche (nicht das ganze Fenster).
pub fn history_table(ui: &mut egui::Ui, id: &str, headers: &[&str], rows: &[Row], expanded: &mut Option<usize>, mut details: impl FnMut(&mut egui::Ui, usize)) {
    let id = Id::unique(("history", id));
    let body = FontId::proportional(font::BODY);
    let head = FontId::proportional(font::CAPTION);
    let gap = 18.0;
    let dot_w = 20.0;
    let ncol = headers.len();
    let mut widths = vec![0.0f32; ncol];
    ui.fonts_mut(|f| {
        for (i, h) in headers.iter().enumerate() {
            widths[i] = widths[i].max(f.layout_no_wrap(h.to_string(), head.clone(), Color32::WHITE).size().x);
        }
        for r in rows {
            for (i, cell) in r.cells.iter().enumerate().take(ncol) {
                widths[i] = widths[i].max(f.layout_no_wrap(cell.text.clone(), body.clone(), Color32::WHITE).size().x);
            }
        }
    });
    let row_h = font::BODY + 14.0;
    let text = c(color::TEXT);
    let muted = c(color::TEXT_MUTED);
    // Kopf
    let (hr, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), font::CAPTION + 10.0), Sense::hover());
    let mut x = hr.left() + dot_w;
    for (i, h) in headers.iter().enumerate() {
        ui.painter().text(egui::pos2(x, hr.center().y), Align2::LEFT_CENTER, *h, head.clone(), muted);
        x += widths[i] + gap;
    }
    ui.painter().hline(hr.x_range(), hr.bottom(), Stroke::new(1.0, c(color::BORDER)));
    let max_h = ui.available_height().max(row_h * 4.0);
    egui::ScrollArea::vertical().id_salt(id.with("rows")).max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
    for (ri, r) in rows.iter().enumerate() {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
        let open = *expanded == Some(ri);
        let bg = if open {
            c(color::SURFACE_ACTIVE)
        } else if resp.hovered() {
            c(color::SURFACE_HOVER)
        } else if ri % 2 == 1 {
            Color32::from_white_alpha(6)
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 4.0, bg);
        ui.painter().circle_filled(egui::pos2(rect.left() + 9.0, rect.center().y), 4.5, r.status.color());
        let mut x = rect.left() + dot_w;
        let mut tip = None;
        for (i, cell) in r.cells.iter().enumerate().take(ncol) {
            let cr = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(widths[i], row_h));
            ui.painter().text(egui::pos2(x, rect.center().y), Align2::LEFT_CENTER, &cell.text, body.clone(), cell.color.unwrap_or(text));
            if !cell.tip.is_empty() && resp.hovered() && ui.rect_contains_pointer(cr) {
                tip = Some(cell.tip.clone());
            }
            x += widths[i] + gap;
        }
        // Pfeil gezeichnet (nicht jede Schrift hat ▾/▴)
        let cx = egui::pos2(rect.right() - 14.0, rect.center().y);
        let pts = if open {
            vec![cx + Vec2::new(-5.0, 3.0), cx + Vec2::new(5.0, 3.0), cx + Vec2::new(0.0, -3.0)]
        } else {
            vec![cx + Vec2::new(-5.0, -3.0), cx + Vec2::new(5.0, -3.0), cx + Vec2::new(0.0, 3.0)]
        };
        ui.painter().add(egui::Shape::convex_polygon(pts, muted, Stroke::NONE));
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if let Some(t) = tip {
            resp.clone().on_hover_text(t);
        }
        if resp.clicked() {
            *expanded = if open { None } else { Some(ri) };
        }
        if *expanded == Some(ri) {
            egui::Frame::new()
                .fill(c(color::SURFACE))
                .corner_radius(4.0)
                .inner_margin(egui::Margin { left: dot_w as i8, right: 12, top: 8, bottom: 10 })
                .outer_margin(egui::Margin { left: 0, right: 0, top: 0, bottom: 6 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.push_id(id.with(ri), |ui| details(ui, ri));
                });
        }
    }
    });
}

/// Protokollzeilen (Fehler, Hinweise) einheitlich: Statuspunkt + Text, markierbar, in einer
/// Bildlaufleiste bis `max_height`.
pub fn log_lines(ui: &mut egui::Ui, id: &str, lines: &[(Status, String)], max_height: f32) {
    egui::ScrollArea::vertical().id_salt(("log", id)).max_height(max_height).auto_shrink([false, true]).show(ui, |ui| {
        for (st, line) in lines {
            ui.horizontal_top(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(12.0, font::BODY + 4.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, st.color());
                let col = if *st == Status::Error { st.color() } else { c(color::TEXT) };
                ui.add(egui::Label::new(RichText::new(line).font(FontId::proportional(font::CAPTION)).color(col)).selectable(true).wrap());
            });
        }
    });
}

/// Wie [`dialog`] (verschiebbar am Griffbereich oben), aber in der Größe veränderbar mit Startgröße `size`. Der Inhalt bekommt
/// die aktuelle Größe des Dialogs (`ui.max_rect()`).
pub fn dialog_sized<R>(ctx: &egui::Context, id: &str, size: Vec2, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let id = Id::unique(("fotodialog", id));
    let screen = ctx.content_rect();
    let mut out = None;
    dialog_window(ctx, id)
        .default_size(size)
        .min_size(Vec2::new(480.0, 320.0))
        .max_size(screen.size() - Vec2::splat(16.0))
        .resizable(true)
        .show(ctx, |ui| {
            drag_strip(ui, id);
            ui.set_min_size(ui.available_size());
            out = Some(add(ui));
        });
    ctx.memory_mut(|m| m.set_modal_layer(LayerId::new(Order::Foreground, id)));
    out.expect("Dialog wurde nicht gezeichnet")
}

/// Einzeiliges Textfeld mit einheitlichem Innenabstand. Ohne festen Rand nimmt egui
/// `button_padding`, das in Menüs und Ausklapplisten (2, 0) ist – dort klebte der Cursor
/// sonst an der Umrandung. Für alle Eingabefelder statt `TextEdit::singleline`.
pub fn text_field(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(text_margin())
}

/// Breite eines kleinen Knopfs (`Button::small`) mit diesem Text.
pub fn small_button_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Small);
    galley.size().x + 2.0 * ui.spacing().button_padding.x
}

/// Hält mehrere Widgets (z. B. einen Stichwort-Chip mit „+“ und „×“) in einer umbrechenden
/// Zeile (`horizontal_wrapped`) zusammen und bricht die Gruppe als Ganzes um. Ein
/// verschachteltes `ui.horizontal` würde dort nie umbrechen: es beansprucht die ganze
/// Restbreite, die Zeile läuft über den Rand und zieht Seitenleisten breiter als das Fenster.
///
/// Zum Umbrechen braucht egui die Breite vorher: `estimate` (z. B. aus
/// [`small_button_width`]) gilt im ersten Frame, danach die gemessene Breite (je `key`).
pub fn keep_together<R>(ui: &mut egui::Ui, key: impl std::hash::Hash + std::fmt::Debug, estimate: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let id = ui.scope_id().with(("keep_together", key));
    let known = ui.ctx().data(|d| d.get_temp::<f32>(id));
    let width = known.unwrap_or(estimate).min(ui.max_rect().width());
    let h = ui.spacing().interact_size.y;
    let r = ui.allocate_ui_with_layout(Vec2::new(width, h), egui::Layout::left_to_right(egui::Align::Center), add);
    let used = r.response.rect.width();
    if known.is_none_or(|k| (k - used).abs() > 0.5) {
        ui.ctx().data_mut(|d| d.insert_temp(id, used));
        ui.ctx().request_repaint();
    }
    r.inner
}

/// Mehrzeiliges Textfeld mit demselben Innenabstand wie [`text_field`].
pub fn text_area(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::multiline(text).margin(text_margin())
}

fn text_margin() -> egui::Margin {
    egui::Margin::symmetric(space::S as i8, space::XS as i8)
}

/// Fenster „Update verfügbar“ mit Versionshinweisen (fotoLib zeigt es beim Öffnen).
/// Erscheint, sobald der Update-Status eine neuere Version meldet, einmal je Programmstart
/// (danach bleibt der Hinweis in der Werkzeugleiste, [`update_hint`]). „Jetzt installieren“
/// bittet fotoSync um die Installation und startet fotoSync, falls es nicht läuft.
pub fn update_dialog(ctx: &egui::Context) {
    use crate::update::{self, Request, Status};
    #[derive(Clone)]
    struct State {
        read_at: f64,
        st: Status,
        closed: bool,
    }
    let id = Id::unique("fotocore-update-dialog");
    let now = ctx.input(|i| i.time);
    let mut s: State = ctx.data(|d| d.get_temp(id)).unwrap_or(State { read_at: -10.0, st: Status::default(), closed: false });
    if s.closed {
        return;
    }
    // Status alle 2 s neu lesen: die Prüfung beim Öffnen läuft im Hintergrund
    if now - s.read_at > 2.0 {
        s.st = Status::load();
        s.read_at = now;
    }
    ctx.request_repaint_after(std::time::Duration::from_secs(2));
    let Some(v) = s.st.newer_available() else {
        ctx.data_mut(|d| d.insert_temp(id, s));
        return;
    };
    if s.st.restart_needed().is_some() || !s.st.activity.is_empty() {
        ctx.data_mut(|d| d.insert_temp(id, s));
        return;
    }
    let mut close = false;
    let mut install = false;
    // Größenveränderbar und groß: die Versionshinweise füllen den freien Platz
    let screen = ctx.content_rect().size();
    let size = Vec2::new(680.0_f32.min(screen.x - 32.0), (screen.y * 0.55).max(420.0));
    dialog_sized(ctx, "update-available", size, |ui| {
        ui.label(RichText::new(tr!("Update verfügbar: Version {v}", v)).text_style(TextStyle::Heading));
        ui.add_space(space::XS);
        ui.label(RichText::new(tr!("Installiert ist Version {old}.", old = update::VERSION)).color(c(color::TEXT_MUTED)));
        let lines = update::note_lines(&s.st.notes);
        if !lines.is_empty() {
            ui.add_space(space::M);
            ui.label(RichText::new(tr!("Neu in dieser Version")).strong());
            ui.add_space(space::XS);
            egui::Frame::new().fill(c(color::CANVAS)).corner_radius(crate::theme::radius::MEDIUM as u8).inner_margin(egui::Margin::same(space::S as i8)).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("update-notes").max_height((ui.available_height() - 150.0).max(160.0)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for (heading, text) in &lines {
                        if *heading {
                            ui.add_space(space::XS);
                            ui.label(RichText::new(text).strong());
                        } else {
                            ui.label(text);
                        }
                    }
                });
            });
        }
        if !s.st.url.is_empty() {
            ui.add_space(space::XS);
            if ui.link(tr!("Versionshinweise auf GitHub")).on_hover_text(&s.st.url).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&s.st.url));
            }
        }
        ui.add_space(space::M);
        ui.label(RichText::new(tr!("fotoSync lädt das Update, prüft die Prüfsumme und installiert es, sobald kein Sync und kein Backup läuft. Offene Fenster danach neu starten.")).color(c(color::TEXT_MUTED)));
        ui.add_space(space::M);
        ui.horizontal(|ui| {
            let b = egui::Button::new(RichText::new(tr!("Jetzt installieren")).strong().color(Color32::WHITE)).fill(c(signal::INFO));
            if ui.add(b).clicked() {
                install = true;
            }
            if ui.button(tr!("Später")).on_hover_text(tr!("Der Hinweis bleibt oben in der Werkzeugleiste.")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
        });
    });
    if install {
        match update::request(Request::Install) {
            Ok(()) => {
                if !crate::relocate::running_programs().contains(&"fotoSync") {
                    crate::relocate::start_fotosync();
                }
            }
            Err(e) => log::warn!("Update anfordern: {e}"),
        }
        close = true;
    }
    s.closed = close;
    ctx.data_mut(|d| d.insert_temp(id, s));
}

/// Hinweis auf Programm-Updates für fotoLib und fotoViewer (in deren Werkzeugleiste).
/// Zeigt nichts, solange es nichts zu melden gibt. Den Stand schreibt fotoSync
/// (`crate::update::Status`); ein Klick bittet fotoSync, das Update zu installieren.
pub fn update_hint(ui: &mut egui::Ui) {
    use crate::update::{self, Request, Status};
    let id = Id::unique("fotocore-update-hint");
    let now = ui.input(|i| i.time);
    let cached: Option<(f64, Status)> = ui.ctx().data(|d| d.get_temp(id));
    let st = match cached {
        Some((t, st)) if now - t < 30.0 => st,
        _ => {
            let st = Status::load();
            ui.ctx().data_mut(|d| d.insert_temp(id, (now, st.clone())));
            st
        }
    };
    if let Some(v) = st.restart_needed() {
        ui.label(RichText::new(tr!("Version {v} installiert", v)).color(c(signal::INFO)))
            .on_hover_text(tr!("Dieses Fenster läuft noch mit Version {old}. Zum Wechseln das Programm schließen und wieder öffnen.", old = update::VERSION));
    } else if !st.activity.is_empty() {
        ui.label(RichText::new(tr!("Update: {what}", what = i18n::t(&st.activity))).color(c(color::TEXT_MUTED)));
    } else if let Some(v) = st.newer_available() {
        let b = ui
            .button(RichText::new(format!("Update {v}")).color(c(signal::INFO)))
            .on_hover_text(tr!(
                "Version {v} ist verfügbar (installiert: {old}).\nKlick: fotoSync lädt das Update, prüft die Prüfsumme und installiert es, sobald kein Sync und kein Backup läuft.\nfotoSync muss dafür laufen.",
                v,
                old = update::VERSION
            ));
        if b.clicked() {
            match update::request(Request::Install) {
                Ok(()) => {
                    let mut st = st.clone();
                    st.activity = crate::tk!("angefordert …").into();
                    ui.ctx().data_mut(|d| d.insert_temp(id, (now, st)));
                }
                Err(e) => log::warn!("Update anfordern: {e}"),
            }
        }
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
}

/// Auswahl „Sprache / Language“: Automatisch · Deutsch · English. Gilt für alle drei Programme
/// (`ui.toml`) und wirkt hier sofort; `true`, wenn umgestellt wurde.
pub fn language_choice(ui: &mut egui::Ui) -> bool {
    use i18n::Choice;
    let id = Id::unique("fotocore-language");
    let mut cur: Choice = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_else(i18n::choice);
    let before = cur;
    ui.horizontal(|ui| {
        // Absichtlich zweisprachig, damit man die Auswahl in jeder Sprache findet
        ui.label("Sprache / Language");
        egui::ComboBox::from_id_salt(id).selected_text(cur.label()).show_ui(ui, |ui| {
            for ch in Choice::ALL {
                ui.selectable_value(&mut cur, ch, ch.label());
            }
        });
    });
    if i18n::forced().is_some() {
        ui.label(RichText::new(tr!("Hinweis: Die Umgebungsvariable FOTO_LANG legt die Sprache gerade fest.")).color(c(color::TEXT_MUTED)));
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, cur));
    if cur == before {
        return false;
    }
    if let Err(e) = i18n::set_choice(cur) {
        log::warn!("Sprache speichern: {e:#}");
    }
    ui.ctx().request_repaint();
    true
}

/// Hinweisleiste „Testmodus“ oben im Fenster (nur im Testmodus, siehe [`crate::testmode`]) mit
/// Knopf zum Zurücksetzen des Testordners. Vor den anderen Panels aufrufen.
pub fn test_mode_banner(ui: &mut egui::Ui) {
    let Some(root) = crate::testmode::root() else { return };
    let id = Id::unique("fotocore-testmode-reset");
    let mut ask: bool = ui.ctx().data(|d| d.get_temp(id)).unwrap_or(false);
    let dark = c(color::CANVAS);
    egui::Panel::top("fotocore-testmode")
        .frame(egui::Frame::new().fill(c(signal::WARNING)).inner_margin(egui::Margin::symmetric(space::M as i8, space::XS as i8)))
        .show_separator_line(false)
        .resizable(false)
        .show(ui, |ui| {
            // Knopf zuerst (rechts), damit er auch in schmalen Fenstern sichtbar bleibt; der Text kürzt sich
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::testmode::reset_requested() {
                    ui.label(RichText::new(tr!("Zurücksetzen beim nächsten Start vorgemerkt")).strong().color(dark));
                } else if ui.add(egui::Button::new(RichText::new(tr!("Testordner zurücksetzen …")).color(c(color::TEXT))).fill(dark)).clicked() {
                    ask = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.label(RichText::new(tr!("TESTMODUS")).strong().color(dark));
                    let text = tr!("wie beim ersten Start – eigene Daten in {dir}; echte Einstellungen und Library bleiben unberührt.", dir = root.display());
                    ui.add(egui::Label::new(RichText::new(text.clone()).color(dark)).truncate()).on_hover_text(format!(
                        "{text}\n\n{}",
                        tr!("Gestartet mit --fresh. Keine MCP-Server, keine Updates, SD-Karten nur nach ausdrücklicher Freigabe.")
                    ));
                });
            });
        });
    if ask {
        let mut close = false;
        dialog(ui.ctx(), "testmode-reset", 440.0, false, |ui| {
            ui.label(RichText::new(tr!("Testordner zurücksetzen?")).text_style(TextStyle::Heading));
            ui.add_space(space::S);
            ui.label(tr!("Alles im Testordner wird gelöscht: Einstellungen, Library-Datenbank, Vorschauen, Modelle und Protokolle des Testmodus. Fotos und die echten Daten bleiben unberührt."));
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Geleert wird beim nächsten Start im Testmodus. Dieses Programm wird jetzt beendet; andere Programme im Testmodus (auch fotoSync im Infobereich) bitte ebenfalls beenden.")).color(c(color::TEXT_MUTED)));
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let b = egui::Button::new(RichText::new(tr!("Zurücksetzen und beenden")).strong().color(Color32::WHITE)).fill(c(signal::REJECT));
                if ui.add(b).clicked() {
                    match crate::testmode::request_reset() {
                        Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => log::warn!("Testordner zurücksetzen: {e:#}"),
                    }
                    close = true;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        });
        if close {
            ask = false;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, ask));
}

/// Öffnet die Rückfrage „Testordner zurücksetzen?“ (Screenshot-Hooks).
pub fn open_test_mode_reset(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(Id::unique("fotocore-testmode-reset"), true));
}

/// Läuft ein Screenshot-Hook (Umgebungsvariable `FOTORATING_…SHOT…`, `FOTOSYNC_…SHOT…`,
/// `FOTOVIEWER_…SHOT…`, `FUJISIMS_…SHOT…`)? Dann soll das Fenster den Nutzer nicht stören.
/// `FOTO_SHOT_VISIBLE=1` zeigt es zum Nachsehen trotzdem normal an.
pub fn shot_hook_active() -> bool {
    if std::env::var_os("FOTO_SHOT_VISIBLE").is_some() {
        return false;
    }
    std::env::vars_os().any(|(k, _)| {
        let k = k.to_string_lossy();
        ["FOTORATING_", "FOTOSYNC_", "FOTOVIEWER_", "FUJISIMS_"].iter().any(|p| k.starts_with(p)) && k.contains("SHOT")
    })
}

/// Fensteroptionen für Screenshot-Hooks: Das Programm zeichnet seine Bilder selbst
/// (`ViewportCommand::Screenshot`), das Fenster muss also nicht sichtbar sein. Es startet
/// ohne Fokus, ohne Taskleisten-Eintrag und außerhalb des Bildschirms (nicht minimiert –
/// minimierte Fenster zeichnen nicht), damit Tests nicht beim Arbeiten oder Spielen stören.
/// Ohne Hook bleibt `vb` unverändert.
pub fn hook_viewport(vb: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if !shot_hook_active() {
        return vb;
    }
    // Maximierte Fenster bekommen eine feste, große Größe (außerhalb gibt es keinen Bildschirm)
    let vb = if vb.maximized == Some(true) { vb.with_maximized(false).with_inner_size([1600.0, 1000.0]) } else { vb };
    vb.with_position([-12000.0, 200.0])
        .with_window_level(egui::WindowLevel::Normal)
        .with_active(false)
        .with_taskbar(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect, pos2};

    /// 20 Chips mit „×“ in einer 300 Punkte breiten umbrechenden Zeile: rechter Rand des
    /// Inhalts und Höhe, je mit verschachteltem `horizontal` bzw. [`keep_together`].
    fn chip_row(together: bool) -> (f32, f32) {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let mut got = (0.0, 0.0);
        // ab dem zweiten Frame mit gemessener Breite
        for _ in 0..3 {
            let input = RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut o = ctx.run_ui(input, |ui| {
                ui.allocate_ui(Vec2::new(300.0, 600.0), |ui| {
                    let left = ui.max_rect().left();
                    let r = ui.horizontal_wrapped(|ui| {
                        for i in 0..20 {
                            let label = format!("#Stichwort{i}");
                            let chip = |ui: &mut egui::Ui| {
                                ui.spacing_mut().item_spacing.x = 1.0;
                                ui.add(egui::Button::new(label.as_str()).small());
                                let _ = ui.small_button("×");
                            };
                            if together {
                                let w = small_button_width(ui, &label) + 1.0 + small_button_width(ui, "×");
                                keep_together(ui, i, w, chip);
                            } else {
                                ui.horizontal(chip);
                            }
                        }
                    });
                    got = (r.response.rect.right() - left, r.response.rect.height());
                });
            });
            o.textures_delta.clear();
        }
        got
    }

    #[test]
    fn chips_wrap_with_keep_together() {
        let (right, _) = chip_row(false);
        assert!(right > 600.0, "verschachteltes horizontal läuft über: {right}");
        let (right, height) = chip_row(true);
        assert!(right <= 300.5, "bleibt in der Breite: {right}");
        assert!(height > 60.0, "mehrere Zeilen: {height}");
    }

    /// Zeigt einen Dialog mit einem Kästchen und spielt Zeigerereignisse ab; gibt die Lage
    /// des Dialogs nach jedem Frame zurück.
    fn run(frames: Vec<Vec<Event>>) -> Vec<Rect> {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let mut out = Vec::new();
        let mut flag = false;
        for ev in std::iter::repeat_n(Vec::new(), 3).chain(frames) {
            let input = RawInput { screen_rect: Some(screen), events: ev, ..Default::default() };
            let mut o = ctx.run_ui(input, |ui| {
                dialog(ui.ctx(), "test-drag", 400.0, false, |ui| {
                    ui.label("Überschrift");
                    ui.add_space(80.0);
                    ui.checkbox(&mut flag, "Kästchen");
                    ui.add_space(80.0);
                });
            });
            o.textures_delta.clear();
            out.push(ctx.memory(|m| m.area_rect(Id::unique(("fotodialog", "test-drag")))).expect("Dialog fehlt"));
        }
        out
    }

    fn drag(from: Pos2, to: Pos2) -> Vec<Vec<Event>> {
        let press = |p, pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let mid = from + (to - from) * 0.5;
        vec![
            vec![Event::PointerMoved(from)],
            vec![press(from, true)],
            vec![Event::PointerMoved(mid)],
            vec![Event::PointerMoved(to)],
            vec![press(to, false)],
            vec![],
        ]
    }

    #[test]
    fn dialog_nicht_ueber_leere_flaeche_ziehbar() {
        let r0 = run(vec![])[0];
        // mitten in die leere Fläche unter dem Kästchen
        let p = pos2(r0.center().x + 120.0, r0.bottom() - 40.0);
        let rects = run(drag(p, p + Vec2::new(60.0, 40.0)));
        // Lage auf halbe Pixel gerundet: unter einem Pixel ist keine Bewegung
        let moved = rects.last().unwrap().min - rects.first().unwrap().min;
        assert!(moved.length() < 1.0, "Dialog darf sich beim Ziehen über die leere Fläche nicht bewegen ({moved:?})");
    }

    #[test]
    fn dialog_am_griff_ziehbar() {
        let r0 = run(vec![])[0];
        // oberer Rand rechts neben der Überschrift
        let p = pos2(r0.right() - 40.0, r0.top() + 8.0);
        let rects = run(drag(p, p + Vec2::new(60.0, 40.0)));
        let moved = rects.last().unwrap().min - rects.first().unwrap().min;
        assert!((moved - Vec2::new(60.0, 40.0)).length() < 2.0, "verschoben um {moved:?}");
    }
}
