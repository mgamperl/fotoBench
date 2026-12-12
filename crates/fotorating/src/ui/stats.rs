//! Library-Statistik (Menü „Ansicht“ → „Library-Statistik …“): Umfang, Zeitraum, Personen,
//! Orte, Kameras und Bewertungen. Die Abfrage ([`fotocore::stats::compute`]) dauert auf
//! großen Libraries über eine Sekunde und läuft deshalb in einem eigenen Thread.

use std::path::PathBuf;
use std::sync::mpsc;

use eframe::egui::{self, Key, RichText, Sense, Vec2};
use fotocore::stats::{Count, Stats};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

pub(super) enum StatsDialog {
    Loading(mpsc::Receiver<Result<Stats, String>>),
    Ready(Box<Stats>),
    Failed(String),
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
    /// Statistik öffnen und im Hintergrund berechnen.
    pub(super) fn open_stats(&mut self) {
        let (tx, rx) = mpsc::channel();
        let reveal = fotocore::hidden::revealed();
        std::thread::spawn(move || {
            let r = fotocore::library::Library::open_default()
                .and_then(|lib| fotocore::stats::compute(&lib.conn, reveal))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
        });
        self.stats = Some(StatsDialog::Loading(rx));
    }

    pub(super) fn ui_stats(&mut self, ctx: &egui::Context) {
        self.run_stats_shot(ctx);
        let Some(d) = &mut self.stats else { return };
        if let StatsDialog::Loading(rx) = d {
            match rx.try_recv() {
                Ok(Ok(s)) => *d = StatsDialog::Ready(Box::new(s)),
                Ok(Err(e)) => *d = StatsDialog::Failed(e),
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
                Err(mpsc::TryRecvError::Disconnected) => *d = StatsDialog::Failed(tr!("Berechnung abgebrochen").into()),
            }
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
            match d {
                StatsDialog::Loading(_) => {
                    ui.add_space(space::L);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr!("Zähle Fotos, Personen und Orte …"));
                    });
                }
                StatsDialog::Failed(e) => {
                    ui.add_space(space::M);
                    ui.label(RichText::new(tr!("Statistik nicht verfügbar: {e}", e)).color(st::REJECT));
                }
                StatsDialog::Ready(s) => {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| stats_body(ui, s));
                }
            }
        });
        if close {
            self.stats = None;
        }
    }

    /// Test: `FOTORATING_STATS_SHOT=<png>` öffnet die Statistik, speichert ein
    /// Bildschirmfoto, sobald sie berechnet ist, und beendet das Programm.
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
            1 if matches!(self.stats, Some(StatsDialog::Ready(_) | StatsDialog::Failed(_))) => {
                *at = Some(std::time::Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 1.0 => {
                let path = PathBuf::from(png);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                *at = Some(std::time::Instant::now());
                STEP.store(3, Ordering::SeqCst);
            }
            3 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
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
