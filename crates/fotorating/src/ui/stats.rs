//! Library-Statistik (Menü „Ansicht“ → „Library-Statistik …“) mit zwei Tabs: „Übersicht“
//! (Umfang, Zeitraum, Personen, Orte, Kameras, Bewertungen – [`fotocore::stats::compute`]) und
//! „KI & Gesichter“ (Stand von Qualitätsmessung, KI-Bewertung, Szenen, Nacktheits-Wert und
//! Gesichtersuche – [`fotocore::stats::analysis`]). Beide Abfragen dauern auf großen Libraries
//! über eine Sekunde und laufen deshalb je in einem eigenen Thread.

use std::path::PathBuf;
use std::sync::mpsc;

use eframe::egui::{self, Key, RichText, Sense, Vec2};
use fotocore::stats::{Analysis, Count, Stats};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

/// Ergebnis einer Abfrage im Hintergrund.
pub(super) enum Load<T> {
    Loading(mpsc::Receiver<Result<T, String>>),
    Ready(Box<T>),
    Failed(String),
}

impl<T: Send + 'static> Load<T> {
    fn spawn(f: impl FnOnce(&fotocore::library::Library) -> anyhow::Result<T> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = fotocore::library::Library::open_default().and_then(|lib| f(&lib)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
        });
        Load::Loading(rx)
    }

    /// Ergebnis abholen; `true`, solange noch gerechnet wird.
    fn poll(&mut self) -> bool {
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

    /// Ergebnis zeigen bzw. Warte- oder Fehlertext.
    fn show(&self, ui: &mut egui::Ui, waiting: &str, body: impl FnOnce(&mut egui::Ui, &T)) {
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
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| body(ui, v));
            }
        }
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

/// Liste mit Balken: Name, Balken (Anteil am größten Wert), Wert.
fn bars(ui: &mut egui::Ui, items: &[Count], name_w: f32, value: impl Fn(&Count) -> String) {
    let max = items.iter().map(|c| c.count).max().unwrap_or(1).max(1) as f32;
    let row_h = font::BODY + space::XS * 1.5;
    for c in items {
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(name_w, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_width(name_w);
                ui.add(egui::Label::new(&c.name).truncate()).on_hover_text(&c.name);
            });
            let bar_w = 140.0;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, row_h), Sense::hover());
            let w = (c.count as f32 / max * bar_w).max(2.0);
            let bar = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - row_h * 0.3), Vec2::new(w, row_h * 0.6));
            ui.painter().rect_filled(bar, radius::SMALL, st::ACCENT);
            ui.label(RichText::new(value(c)).color(st::MUTED));
        });
    }
}

/// Säulen je Jahr (Aufnahmen); Jahreszahl zweistellig darunter, Details beim Darüberfahren.
/// Fehlende Jahre zwischen dem ersten und letzten bekommen eine leere Säule.
fn year_chart(ui: &mut egui::Ui, years: &[Count]) {
    let (Some(first), Some(last)) = (years.first().and_then(|y| y.name.parse::<i32>().ok()), years.last().and_then(|y| y.name.parse::<i32>().ok())) else {
        return;
    };
    let n = (last - first + 1).max(1) as usize;
    let max = years.iter().map(|c| c.count).max().unwrap_or(1).max(1) as f32;
    let chart_h = 110.0;
    let label_h = font::SMALL + space::XS;
    let w = ui.available_width().min(n as f32 * 40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, chart_h + label_h), Sense::hover());
    let slot = w / n as f32;
    let p = ui.painter();
    for i in 0..n {
        let year = first + i as i32;
        let c = years.iter().find(|c| c.name == year.to_string());
        let x0 = rect.left() + i as f32 * slot;
        let col = egui::Rect::from_min_size(egui::pos2(x0, rect.top()), Vec2::new(slot, chart_h + label_h));
        if let Some(c) = c {
            let h = (c.count as f32 / max * chart_h).max(2.0);
            let bar = egui::Rect::from_min_max(egui::pos2(x0 + slot * 0.15, rect.top() + chart_h - h), egui::pos2(x0 + slot * 0.85, rect.top() + chart_h));
            p.rect_filled(bar, radius::SMALL, st::ACCENT);
        }
        p.text(
            egui::pos2(col.center().x, rect.top() + chart_h + space::XS / 2.0),
            egui::Align2::CENTER_TOP,
            format!("{:02}", year.rem_euclid(100)),
            st::body(font::SMALL),
            st::MUTED,
        );
        let tip = match c {
            Some(c) => tr!("{year}: {n} Aufnahmen · {size}", year, n = num(c.count), size = fotocore::size_text(c.bytes as u64)),
            None => tr!("{year}: keine Aufnahmen", year),
        };
        ui.interact(col, ui.scope_id().with(("jahr", year)), Sense::hover()).on_hover_text(tip);
    }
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
        fotocore::ui_kit::dialog_sized(ctx, "library-stats", Vec2::new(760.0, 860.0), |ui| {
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
            match d.tab {
                StatsTab::Overview => d.overview.show(ui, tr!("Zähle Fotos, Personen und Orte …"), stats_body),
                StatsTab::Analysis => d.analysis.show(ui, tr!("Zähle KI-Werte und Gesichter …"), analysis_body),
            }
        });
        if close {
            self.stats = None;
        }
    }

    /// Test: `FOTORATING_STATS_SHOT=<png>` öffnet die Statistik, speichert ein
    /// Bildschirmfoto des Tabs „Übersicht“, sobald sie berechnet ist, dann eines des Tabs
    /// „KI & Gesichter“ als `<name>_ki.png` daneben, und beendet das Programm.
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
            step @ (2 | 4) if t > 1.0 => {
                let mut path = PathBuf::from(&png);
                if step == 4 {
                    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    path.set_file_name(format!("{stem}_ki.png"));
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
            5 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

fn stats_body(ui: &mut egui::Ui, s: &Stats) {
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
    ui.add_space(space::S);
    year_chart(ui, &s.years);

    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        section(ui, tr!("Personen"));
        ui.label(tr!("{persons} Personen auf {shots} Aufnahmen", persons = num(s.persons), shots = num(s.with_persons)));
        ui.add_space(space::XS);
        bars(ui, &s.top_persons, 120.0, |c| num(c.count));
        section(ui, tr!("Kameras"));
        bars(ui, &s.cameras, 120.0, |c| num(c.count));

        let ui = &mut cols[1];
        section(ui, tr!("Orte"));
        ui.label(RichText::new(tr!("Ereignisnamen der Ordner")).color(st::MUTED)).on_hover_text(
            tr!("Aus Ordnernamen mit Datum vorn, z. B. 20130828_Hamburg → Hamburg. Gleich benannte Ereignisse werden zusammengezählt. GPS-Positionen stehen nicht im Index."),
        );
        ui.add_space(space::XS);
        if s.places.is_empty() {
            ui.label(RichText::new(tr!("Keine Ordner mit Ereignisnamen")).color(st::MUTED));
        }
        bars(ui, &s.places, 120.0, |c| num(c.count));
        section(ui, tr!("Bewertungen"));
        egui::Grid::new(ui.scope_id().with("bewertung")).num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
            for (i, n) in s.stars.iter().enumerate().rev() {
                ui.label(RichText::new("★".repeat(i + 1)).color(st::RATING));
                ui.label(num(*n));
                ui.end_row();
            }
            pair(ui, "Pick", num(s.picks));
            pair(ui, "Reject", num(s.rejects));
        });
    });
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

fn analysis_body(ui: &mut egui::Ui, a: &Analysis) {
    ui.columns(2, |cols| {
        analysis_ai(&mut cols[0], a);
        analysis_faces(&mut cols[1], a);
    });
}

/// Linke Spalte: KI-Bewertung, Nacktheits-Wert, Szenen.
fn analysis_ai(ui: &mut egui::Ui, a: &Analysis) {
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
    ui.label(tr!("{n} Fotos, davon {likely} ab {pct} %", n = num(a.nude_done), likely = num(a.nude_likely), pct = (fotocore::stats::NUDE_LIKELY * 100.0).round() as i64));

    section(ui, tr!("Szenen"));
    if a.scenes.is_empty() {
        ui.label(RichText::new(tr!("Noch keine Fotos eingeordnet")).color(st::MUTED));
    }
    let scenes: Vec<Count> =
        a.scenes.iter().map(|c| Count { name: fotocore::quality_ai::scene_label(&c.name).map(str::to_string).unwrap_or_else(|| c.name.clone()), ..c.clone() }).collect();
    bars(ui, &scenes, 130.0, |c| num(c.count));
}

/// Rechte Spalte: klassische Messung, Gesichtersuche, Gesichter und Personen.
fn analysis_faces(ui: &mut egui::Ui, a: &Analysis) {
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
}
