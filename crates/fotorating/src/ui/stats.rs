//! Library-Statistik (Menü „Ansicht“ → „Library-Statistik …“) mit zwei Tabs: „Übersicht“
//! (Umfang, Zeitraum, Personen, Orte, Kameras, Bewertungen – [`fotocore::stats::compute`]) und
//! „KI & Gesichter“ (Stand von Qualitätsmessung, KI-Bewertung, Szenen, Nacktheits-Wert und
//! Gesichtersuche – [`fotocore::stats::analysis`]). Beide Abfragen dauern auf großen Libraries
//! über eine Sekunde und laufen deshalb je in einem eigenen Thread.
//!
//! Ein Klick auf einen Eintrag (Person, Kamera, Objektiv, Ort, Stichwort, Sterne, Szene …)
//! schließt die Statistik und öffnet die Galerie mit einer Suche danach ([`Jump`]); ein Klick
//! auf den Zeitstrahl sucht diesen Monat, Ziehen darüber einen Zeitraum.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;

use eframe::egui::{self, Key, Margin, RichText, Sense, Vec2};
use fotocore::album::{LabelFilter, Query};
use fotocore::filter::Cond;
use fotocore::stats::{Analysis, Count, Stats};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};

use super::{App, Mode, timeline};
use crate::db::Source;
use crate::style as st;

/// Suche, zu der ein Klick in der Statistik führt.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Jump {
    pub query: Query,
    pub labels: LabelFilter,
}

impl Jump {
    fn query(query: Query) -> Option<Jump> {
        Some(Jump { query, labels: LabelFilter::All })
    }
}

/// Ergebnis einer Abfrage im Hintergrund.
pub(super) enum Load<T> {
    Loading(mpsc::Receiver<Result<T, String>>),
    Ready(Box<T>),
    Failed(String),
}

impl<T: Send + 'static> Load<T> {
    pub(super) fn spawn(f: impl FnOnce(&fotocore::library::Library) -> anyhow::Result<T> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = fotocore::library::Library::open_default().and_then(|lib| f(&lib)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
        });
        Load::Loading(rx)
    }

    /// Ergebnis abholen; `true`, solange noch gerechnet wird.
    pub(super) fn poll(&mut self) -> bool {
        let Load::Loading(rx) = self else { return false };
        match rx.try_recv() {
            Ok(Ok(v)) => *self = Load::Ready(Box::new(v)),
            Ok(Err(e)) => *self = Load::Failed(e),
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => *self = Load::Failed(tr!("Berechnung abgebrochen").into()),
        }
        false
    }

    fn done(&self) -> bool {
        !matches!(self, Load::Loading(_))
    }

    /// Ergebnis zeigen bzw. Warte- oder Fehlertext; der Inhalt bekommt Innenabstand, rechts
    /// mehr für die Bildlaufleiste.
    fn show(&self, ui: &mut egui::Ui, waiting: &str, body: impl FnOnce(&mut egui::Ui, &T) -> Option<Jump>) -> Option<Jump> {
        match self {
            Load::Loading(_) => {
                ui.add_space(space::L);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(waiting);
                });
            }
            Load::Failed(e) => {
                ui.add_space(space::M);
                ui.label(RichText::new(tr!("Statistik nicht verfügbar: {e}", e)).color(st::REJECT));
            }
            Load::Ready(v) => {
                let margin = Margin { left: space::S as i8, right: space::L as i8, top: 0, bottom: space::L as i8 };
                return egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| egui::Frame::new().inner_margin(margin).show(ui, |ui| body(ui, v)).inner).inner;
            }
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StatsTab {
    Overview,
    Analysis,
}

pub(super) struct StatsDialog {
    tab: StatsTab,
    overview: Load<Stats>,
    analysis: Load<Analysis>,
}

/// „63.414“ bzw. „63,414“ (Tausendertrenner je Sprache)
fn num(n: i64) -> String {
    let out = fotocore::count_text(n.unsigned_abs());
    if n < 0 { format!("-{out}") } else { out }
}

/// „2001-11-03T16:15:04“ → „03.11.2001“ (Englisch „2001-11-03“)
fn date(iso: &str) -> String {
    match (iso.get(0..4), iso.get(5..7), iso.get(8..10)) {
        (Some(y), Some(m), Some(d)) if fotocore::i18n::lang() == fotocore::i18n::Lang::En => format!("{y}-{m}-{d}"),
        (Some(y), Some(m), Some(d)) => format!("{d}.{m}.{y}"),
        _ => iso.to_string(),
    }
}

fn kind_name(k: &str) -> String {
    match k {
        "raw" => "RAW".into(),
        "jpeg" => "JPG".into(),
        "heif" => "HEIF".into(),
        "png" => "PNG".into(),
        "video" => tr!("Videos").into(),
        "other" => tr!("Sonstige").into(),
        o => o.to_uppercase(),
    }
}

/// Liste mit Balken: Name, Balken (Anteil am größten Wert), Wert. Jede Zeile ist anklickbar
/// (`tip` erklärt, wonach dann gesucht wird); gibt den Index der angeklickten Zeile zurück.
fn bars(ui: &mut egui::Ui, id: &str, items: &[Count], name_w: f32, tip: impl Fn(&Count) -> String) -> Option<usize> {
    let max = items.iter().map(|c| c.count).max().unwrap_or(1).max(1) as f32;
    let row_h = font::BODY + space::XS * 1.5;
    let value_w = 56.0;
    let mut clicked = None;
    for (i, c) in items.iter().enumerate() {
        let row = ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(name_w, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_width(name_w);
                ui.add(egui::Label::new(&c.name).truncate().selectable(false));
            });
            // Balken passt sich der Spalte an, damit nichts am Rand klebt
            let bar_w = (ui.available_width() - value_w - space::S).clamp(40.0, 180.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, row_h), Sense::hover());
            let w = (c.count as f32 / max * bar_w).max(2.0);
            let bar = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - row_h * 0.3), Vec2::new(w, row_h * 0.6));
            ui.painter().rect_filled(bar, radius::SMALL, st::ACCENT);
            ui.add(egui::Label::new(RichText::new(num(c.count)).color(st::MUTED)).selectable(false));
        });
        let r = ui.interact(row.response.rect, ui.scope_id().with((id, i)), Sense::click());
        if r.hovered() {
            ui.painter().rect_filled(row.response.rect.expand(space::XS / 2.0), radius::SMALL, st::accent_alpha(28));
        }
        if r.on_hover_text(tip(c)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// Zwei Spalten mit Abstand dazwischen; jede Spalte kann eine Suche auslösen.
fn two_columns(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui) -> Option<Jump>, right: impl FnOnce(&mut egui::Ui) -> Option<Jump>) -> Option<Jump> {
    let mut jump = None;
    ui.columns(2, |cols| {
        let l = egui::Frame::new().inner_margin(Margin { right: space::L as i8, ..Margin::ZERO }).show(&mut cols[0], left).inner;
        let r = egui::Frame::new().inner_margin(Margin { left: space::S as i8, ..Margin::ZERO }).show(&mut cols[1], right).inner;
        jump = l.or(r);
    });
    jump
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(space::M);
    ui.label(RichText::new(title).font(st::semibold(font::HEADING)));
    ui.add_space(space::XS);
}

fn pair(ui: &mut egui::Ui, label: &str, value: String) {
    ui.label(RichText::new(label).color(st::MUTED));
    ui.label(value);
    ui.end_row();
}

impl App {
    /// Statistik öffnen und im Hintergrund berechnen (beide Tabs zugleich).
    pub(super) fn open_stats(&mut self) {
        let reveal = fotocore::hidden::revealed();
        self.stats = Some(StatsDialog {
            tab: StatsTab::Overview,
            overview: Load::spawn(move |lib| fotocore::stats::compute(&lib.conn, reveal)),
            analysis: Load::spawn(move |lib| fotocore::stats::analysis(lib, reveal, fotofaces::quality::MODEL_ID, fotofaces::MODEL_ID)),
        });
    }

    pub(super) fn ui_stats(&mut self, ctx: &egui::Context) {
        self.run_stats_shot(ctx);
        let Some(d) = &mut self.stats else { return };
        if d.overview.poll() | d.analysis.poll() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let mut close = false;
        let mut jump = None;
        fotocore::ui_kit::dialog_sized(ctx, "library-stats", Vec2::new(800.0, 880.0), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Library-Statistik")).font(st::semibold(font::TITLE)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                });
            });
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                for (t, label, tip) in [
                    (StatsTab::Overview, tr!("Übersicht"), tr!("Umfang, Zeitraum, Personen, Orte, Kameras und Bewertungen")),
                    (StatsTab::Analysis, tr!("KI & Gesichter"), tr!("Wie weit Bildqualität, KI-Bewertung und Gesichtersuche schon gerechnet sind")),
                ] {
                    if ui.selectable_label(d.tab == t, RichText::new(label).font(st::semibold(font::BODY))).on_hover_text(tip).clicked() {
                        d.tab = t;
                    }
                }
            });
            ui.separator();
            jump = match d.tab {
                StatsTab::Overview => d.overview.show(ui, tr!("Zähle Fotos, Personen und Orte …"), stats_body),
                StatsTab::Analysis => d.analysis.show(ui, tr!("Zähle KI-Werte und Gesichter …"), analysis_body),
            };
        });
        if let Some(j) = jump {
            self.stats = None;
            self.jump_to_search(j);
        } else if close {
            self.stats = None;
        }
    }

    /// Galerie über die ganze Library mit dieser Suche öffnen (Klick in der Statistik).
    pub(super) fn jump_to_search(&mut self, j: Jump) {
        // Quelle vorher lösen: `open` würde beim Verlassen eines dynamischen Albums die
        // Suche zurücksetzen
        self.source = None;
        if !j.query.date_from.is_empty() || !j.query.date_to.is_empty() {
            self.timeline_open = true;
        }
        self.query = j.query;
        self.filter = j.labels;
        self.filter_bar = true;
        self.mode = Mode::Grid;
        self.open(Source::All);
    }

    /// Test: `FOTORATING_STATS_SHOT=<png>` öffnet die Statistik, speichert ein
    /// Bildschirmfoto des Tabs „Übersicht“, sobald sie berechnet ist, dann eines des Tabs
    /// „KI & Gesichter“ als `<name>_ki.png` daneben. Danach zieht es mit eingespeisten
    /// Mausereignissen über den Zeitstrahl der Übersicht (→ Galerie mit Datumsfilter und
    /// Zeitstrahl in der Suchleiste, `<name>_suche.png`), zieht dort einen anderen Zeitraum
    /// (`<name>_suche2.png`) und beendet das Programm. Ergebnisse stehen im Log.
    fn run_stats_shot(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(png) = std::env::var_os("FOTORATING_STATS_SHOT") else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        match STEP.load(Ordering::SeqCst) {
            0 if t > 2.0 => {
                self.open_stats();
                STEP.store(1, Ordering::SeqCst);
            }
            1 if self.stats.as_ref().is_some_and(|d| d.overview.done() && d.analysis.done()) => {
                *at = Some(std::time::Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            // 2: Übersicht, 4: „KI & Gesichter“ (erst einen Schritt später umschalten, denn das
            // Bild zeigt den Frame, in dem es angefordert wurde)
            step @ (2 | 4 | 8 | 10) if t > 1.0 => {
                let mut path = PathBuf::from(&png);
                let suffix = match step {
                    4 => "_ki",
                    8 => "_suche",
                    10 => "_suche2",
                    _ => "",
                };
                if !suffix.is_empty() {
                    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    path.set_file_name(format!("{stem}{suffix}.png"));
                }
                if step >= 8 {
                    log::info!("Statistik-Prüfung: Suche „{}“, {} Aufnahmen", self.query.describe(), self.groups.len());
                }
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                *at = Some(std::time::Instant::now());
                STEP.store(step + 1, Ordering::SeqCst);
            }
            3 if t > 1.0 => {
                if let Some(d) = &mut self.stats {
                    d.tab = StatsTab::Analysis;
                }
                *at = Some(std::time::Instant::now());
                STEP.store(4, Ordering::SeqCst);
            }
            // zurück zur Übersicht, dann über ihren Zeitstrahl ziehen (30 % → 55 % der Breite)
            5 if t > 1.0 => {
                if let Some(d) = &mut self.stats {
                    d.tab = StatsTab::Overview;
                }
                *at = Some(std::time::Instant::now());
                STEP.store(6, Ordering::SeqCst);
            }
            6 if t > 1.0 => {
                if let Some(r) = timeline::last_rect(ctx, "statistik") {
                    queue_drag(r, 0.30, 0.55);
                }
                *at = Some(std::time::Instant::now());
                STEP.store(7, Ordering::SeqCst);
            }
            7 if t > 1.5 => {
                log::info!("Statistik-Prüfung: nach dem Ziehen offen: {}", self.stats.is_some());
                *at = Some(std::time::Instant::now());
                STEP.store(8, Ordering::SeqCst);
            }
            // im Zeitstrahl der Suchleiste einen anderen Zeitraum ziehen (70 % → 90 %)
            9 if t > 1.0 => {
                if let Some(r) = timeline::last_rect(ctx, "suche") {
                    queue_drag(r, 0.70, 0.90);
                }
                *at = Some(std::time::Instant::now());
                STEP.store(10, Ordering::SeqCst);
            }
            11 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    /// Eingespeiste Mausereignisse des Statistik-Hooks (je Frame ein Schritt), aus
    /// `raw_input_hook` – nur so kommen sie in den Zeigerzustand des Frames.
    pub(super) fn stats_shot_input(&mut self, raw: &mut egui::RawInput) {
        if let Some(events) = DRAG.lock().unwrap_or_else(|e| e.into_inner()).pop_front() {
            raw.events.extend(events);
        }
    }
}

/// Mausereignisse des Hooks, je Eintrag ein Frame.
static DRAG: std::sync::Mutex<VecDeque<Vec<egui::Event>>> = std::sync::Mutex::new(VecDeque::new());

/// Ziehen über `r` von `from` bis `to` (Anteile der Breite) einreihen.
fn queue_drag(r: egui::Rect, from: f32, to: f32) {
    let y = r.center().y - space::S;
    let x = |f: f32| r.left() + r.width() * f;
    let button = |p: egui::Pos2, pressed: bool| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let a = egui::pos2(x(from), y);
    let b = egui::pos2(x(to), y);
    let mut q = DRAG.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(vec![egui::Event::PointerMoved(a)]);
    q.push_back(vec![button(a, true)]);
    for i in 1..=6 {
        q.push_back(vec![egui::Event::PointerMoved(a + (b - a) * (i as f32 / 6.0))]);
    }
    q.push_back(vec![button(b, false)]);
    // Zeiger weg, damit kein Tooltip im Bild steht
    q.push_back(vec![egui::Event::PointerGone]);
}

fn stats_body(ui: &mut egui::Ui, s: &Stats) -> Option<Jump> {
    let mut jump = None;
    section(ui, tr!("Umfang"));
    egui::Grid::new(ui.scope_id().with("umfang")).num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
        pair(ui, tr!("Aufnahmen"), num(s.groups));
        pair(ui, tr!("Dateien"), trn!(s.folders, "{files} in {n} Ordner", "{files} in {n} Ordnern", files = num(s.files), n = num(s.folders)));
        pair(ui, tr!("Speicherplatz"), fotocore::size_text(s.bytes as u64));
        for k in &s.kinds {
            pair(ui, &kind_name(&k.name), tr!("{n} Dateien · {size}", n = num(k.count), size = fotocore::size_text(k.bytes as u64)));
        }
    });

    section(ui, tr!("Zeitraum"));
    let span = match (&s.first, &s.last) {
        (Some(a), Some(b)) => tr!("{from} bis {to}", from = date(a), to = date(b)),
        _ => tr!("keine Aufnahmen mit Datum").into(),
    };
    ui.label(span);
    if s.undated > 0 {
        ui.label(RichText::new(tr!("{n} Aufnahmen ohne Aufnahmedatum", n = num(s.undated))).color(st::MUTED));
    }
    ui.label(RichText::new(tr!("Aufnahmen je Monat – klicken sucht den Monat, Ziehen einen Zeitraum")).color(st::MUTED));
    ui.add_space(space::S);
    let series = fotocore::stats::month_series(&s.months);
    if let Some((from, to)) = timeline::timeline(ui, "statistik", &series, None, 110.0) {
        jump = Jump::query(Query { date_from: from, date_to: to, ..Query::default() });
    }

    let more = two_columns(
        ui,
        |ui| {
            let mut j = None;
            section(ui, tr!("Personen"));
            ui.label(tr!("{persons} Personen auf {shots} Aufnahmen", persons = num(s.persons), shots = num(s.with_persons)));
            ui.add_space(space::XS);
            if let Some(i) = bars(ui, "personen", &s.top_persons, 120.0, |c| tr!("Fotos mit {name} suchen", name = c.name)) {
                j = Jump::query(Query { persons: vec![s.top_persons[i].name.clone()], ..Query::default() });
            }
            section(ui, tr!("Kameras"));
            if let Some(i) = bars(ui, "kameras", &s.cameras, 120.0, |c| tr!("Fotos mit der Kamera {name} suchen", name = c.name)) {
                j = Jump::query(Query { camera: s.cameras[i].name.clone(), ..Query::default() });
            }
            section(ui, tr!("Objektive"));
            if s.lenses.is_empty() {
                ui.label(RichText::new(tr!("Keine Objektive in den Aufnahmedaten")).color(st::MUTED));
            }
            if let Some(i) = bars(ui, "objektive", &s.lenses, 120.0, |c| tr!("Fotos mit dem Objektiv {name} suchen", name = c.name)) {
                j = Jump::query(Query { lens: s.lenses[i].name.clone(), ..Query::default() });
            }
            j
        },
        |ui| {
            let mut j = None;
            section(ui, tr!("Orte"));
            ui.label(RichText::new(tr!("Ereignisnamen der Ordner")).color(st::MUTED)).on_hover_text(
                tr!("Aus Ordnernamen mit Datum vorn, z. B. 20130828_Hamburg → Hamburg. Gleich benannte Ereignisse werden zusammengezählt. GPS-Positionen stehen nicht im Index."),
            );
            ui.add_space(space::XS);
            if s.places.is_empty() {
                ui.label(RichText::new(tr!("Keine Ordner mit Ereignisnamen")).color(st::MUTED));
            }
            if let Some(i) = bars(ui, "orte", &s.places, 120.0, |c| tr!("Fotos des Ereignisses „{name}“ suchen", name = c.name)) {
                j = Jump::query(Query { event: s.places[i].name.clone(), ..Query::default() });
            }
            section(ui, tr!("Stichwörter"));
            if s.keywords.is_empty() {
                ui.label(RichText::new(tr!("Keine Stichwörter vergeben")).color(st::MUTED));
            }
            if let Some(i) = bars(ui, "stichwoerter", &s.keywords, 120.0, |c| tr!("Fotos mit dem Stichwort {name} suchen", name = c.name)) {
                j = Jump::query(Query { keywords: vec![s.keywords[i].name.clone()], ..Query::default() });
            }
            section(ui, tr!("Bewertungen"));
            let mut rows: Vec<(RichText, i64, LabelFilter, String)> = s
                .stars
                .iter()
                .enumerate()
                .rev()
                .map(|(i, n)| (RichText::new("★".repeat(i + 1)).color(st::RATING), *n, LabelFilter::MinStars(i as u8 + 1), tr!("Fotos mit mindestens {n} Sternen suchen", n = i + 1)))
                .collect();
            rows.push((RichText::new("Pick").color(st::MUTED), s.picks, LabelFilter::Picks, tr!("Fotos mit Pick suchen").into()));
            rows.push((RichText::new("Reject").color(st::MUTED), s.rejects, LabelFilter::Rejects, tr!("Fotos mit Reject suchen").into()));
            egui::Grid::new(ui.scope_id().with("bewertung")).num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
                for (label, n, filter, tip) in rows {
                    let a = ui.add(egui::Label::new(label).sense(Sense::click()));
                    let b = ui.add(egui::Label::new(num(n)).sense(Sense::click()));
                    ui.end_row();
                    if (a | b).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        j = Some(Jump { query: Query::default(), labels: filter });
                    }
                }
            });
            j
        },
    );
    jump.or(more)
}

/// „1.234 von 5.000 Fotos (25 %)“ mit Fortschrittsbalken darunter (Spaltenbreite).
fn progress(ui: &mut egui::Ui, done: i64, total: i64) {
    // abgerundet nach unten, damit „100 %“ nur bei wirklich allen steht
    let pct = if total > 0 { (done * 100 / total).clamp(0, 100) } else { 0 };
    ui.label(tr!("{done} von {total} Fotos ({pct} %)", done = num(done), total = num(total), pct));
    let frac = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(320.0), space::S), Sense::hover());
    ui.painter().rect_filled(rect, radius::SMALL, st::SURFACE_ACTIVE);
    if frac > 0.0 {
        ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, Vec2::new((rect.width() * frac).max(2.0), rect.height())), radius::SMALL, st::ACCENT);
    }
}

fn analysis_body(ui: &mut egui::Ui, a: &Analysis) -> Option<Jump> {
    two_columns(ui, |ui| analysis_ai(ui, a), |ui| analysis_faces(ui, a))
}

/// Linke Spalte: KI-Bewertung, Nacktheits-Wert, Szenen.
fn analysis_ai(ui: &mut egui::Ui, a: &Analysis) -> Option<Jump> {
    let mut jump = None;
    section(ui, tr!("KI-Bewertung und Einordnung"));
    ui.label(RichText::new(tr!("Qualität, Schärfe und Szene laut KI-Modell (SigLIP); rechnet im Hintergrund, wenn „KI-Bewertung“ eingeschaltet ist.")).color(st::MUTED));
    ui.add_space(space::XS);
    progress(ui, a.ai_done, a.photos);
    if a.ai_outdated > 0 {
        ui.label(RichText::new(tr!("{n} Fotos mit älterem KI-Wert (werden neu berechnet)", n = num(a.ai_outdated))).color(st::MUTED))
            .on_hover_text(tr!("Datei seit der Bewertung geändert, neues Modell oder zur Neuberechnung vorgemerkt. Der alte Wert gilt bis dahin weiter."));
    }
    ui.add_space(space::S);
    ui.label(RichText::new(tr!("Nacktheits-Wert")).color(st::MUTED))
        .on_hover_text(tr!("Wahrscheinlichkeit für Nacktheit laut KI, für den Filter „Nacktheit (KI)“. Kommt aus demselben Bildvektor wie die KI-Bewertung."));
    let pct = (fotocore::stats::NUDE_LIKELY * 100.0).round() as i64;
    let r = ui.add(egui::Label::new(tr!("{n} Fotos, davon {likely} ab {pct} %", n = num(a.nude_done), likely = num(a.nude_likely), pct)).sense(Sense::click()));
    if r.on_hover_text(tr!("Fotos mit Nacktheits-Wert ab {pct} % suchen", pct)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        jump = Jump::query(Query { conds: vec![Cond::range("ai_nude", Some(fotocore::stats::NUDE_LIKELY), None)], ..Query::default() });
    }

    section(ui, tr!("Szenen"));
    if a.scenes.is_empty() {
        ui.label(RichText::new(tr!("Noch keine Fotos eingeordnet")).color(st::MUTED));
    }
    let scenes: Vec<Count> =
        a.scenes.iter().map(|c| Count { name: fotocore::quality_ai::scene_label(&c.name).map(str::to_string).unwrap_or_else(|| c.name.clone()), ..c.clone() }).collect();
    if let Some(i) = bars(ui, "szenen", &scenes, 130.0, |c| tr!("Fotos der Szene „{name}“ suchen", name = c.name)) {
        // gespeicherter Filterwert ist die deutsche Bezeichnung (siehe quality_ai::SCENES)
        let key = &a.scenes[i].name;
        if let Some(s) = fotocore::quality_ai::SCENES.iter().find(|s| s.0 == key) {
            jump = Jump::query(Query { conds: vec![Cond::one_of("scene", vec![s.1.to_string()])], ..Query::default() });
        }
    }
    jump
}

/// Rechte Spalte: klassische Messung, Gesichtersuche, Gesichter und Personen.
fn analysis_faces(ui: &mut egui::Ui, a: &Analysis) -> Option<Jump> {
    section(ui, tr!("Bildqualität (klassisch)"));
    ui.label(RichText::new(tr!("Gemessene Schärfe, Belichtung, Rauschen und Serien.")).color(st::MUTED));
    ui.add_space(space::XS);
    progress(ui, a.quality_done, a.photos);

    section(ui, tr!("Gesichter"));
    ui.label(RichText::new(tr!("Auf Gesichter durchsucht")).color(st::MUTED));
    ui.add_space(space::XS);
    progress(ui, a.face_scanned, a.face_targets);
    ui.add_space(space::S);
    egui::Grid::new(ui.scope_id().with("gesichter")).num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
        pair(ui, tr!("Gefundene Gesichter"), trn!(a.with_faces, "{faces} auf {n} Foto", "{faces} auf {n} Fotos", faces = num(a.faces_total()), n = num(a.with_faces)));
        pair(ui, tr!("Benannt"), num(a.faces_named));
        pair(ui, tr!("Vorgeschlagen"), num(a.faces_suggested));
        pair(ui, tr!("Unbekannt"), num(a.faces_unknown));
        ui.label(RichText::new(tr!("Unter den Grenzen")).color(st::MUTED))
            .on_hover_text(tr!("Zu kleine oder unsichere Gesichter, ausgeblendet durch Mindestgröße und Mindestsicherheit (Personen → „Was zählt als Gesicht“)."));
        ui.label(num(a.faces_small));
        ui.end_row();
        pair(ui, tr!("Ignoriert"), num(a.faces_ignored));
        pair(ui, tr!("Personen"), tr!("{n} ({with} mit bestätigten Gesichtern)", n = num(a.persons), with = num(a.persons_with_faces)));
    });
    None
}
