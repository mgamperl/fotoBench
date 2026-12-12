//! Statuszeile unten: Bewertung und Daten des aktuellen Bilds, Schärfe, Fortschritt und
//! Meldungen.

use std::time::Duration;

use eframe::egui::{self, RichText, Sense, Vec2};
use fotocore::theme::{font, space};
use fotocore::{i18n, tr, trn};
use fotocore::xmp::{ColorLabel, Labels, Pick};

use crate::style as st;

use super::marks;
use super::{App, Mode, GOLD, PICK_GREEN, REJECT_RED, DELETE_PURPLE};

impl App {
    pub(super) fn ui_status(&mut self, ui: &mut egui::Ui) {
        let dot = |ui: &mut egui::Ui| {
            ui.label(RichText::new("·").color(st::FAINT));
        };
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            if let Some(g) = self.current().cloned() {
                ui.label(RichText::new(&g.stem).font(st::semibold(font::BODY)).color(st::TEXT));
                ui.label(RichText::new(g.kinds_label()).color(st::MUTED));
                dot(ui);
                ui.label(RichText::new(g.taken.replace('T', " ")).color(st::MUTED));
                let cam = format!("{} {}", g.camera, g.lens);
                if !cam.trim().is_empty() {
                    dot(ui);
                    ui.label(RichText::new(cam.trim()).color(st::MUTED));
                }
                ui.add_space(space::S);
                labels_widget(ui, &g.labels, 15.0);
                if g.color != ColorLabel::None {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    marks::dot(ui.painter(), r.center(), 6.0, g.color);
                    ui.label(RichText::new(g.color.name_de()).color(st::MUTED));
                }
                if g.nsfw() {
                    ui.label(RichText::new("NSFW").color(marks::NSFW_COLOR));
                }
                if !g.persons.is_empty() || !g.keywords.is_empty() {
                    dot(ui);
                    let mut words: Vec<String> = g.persons.iter().map(|p| format!("👤 {p}")).collect();
                    words.extend(g.keywords.iter().filter(|k| !g.persons.iter().any(|p| p.eq_ignore_ascii_case(k))).map(|k| format!("#{k}")));
                    let all = words.join("  ");
                    let short: String = if words.len() > 6 { format!("{}  …", words[..6].join("  ")) } else { all.clone() };
                    ui.label(RichText::new(short).color(st::MUTED)).on_hover_text(all);
                }
                if let Some((text, color, tip)) = self.current_idx().and_then(|gi| self.quality_short(gi)) {
                    dot(ui);
                    ui.label(RichText::new(text).color(color)).on_hover_text(tip);
                }
                if let Some(d) = g.display(self.raw_mode).and_then(|p| self.infos.get(p)).and_then(|i| i.duration) {
                    // Videos: Dauer statt Fokuspunkt
                    dot(ui);
                    ui.label(RichText::new(tr!("Video {d}", d = fotocore::video::fmt_duration(d))).color(st::MUTED));
                } else if let Some(info) = g.display(self.raw_mode).and_then(|p| self.infos.get(p)) {
                    dot(ui);
                    ui.label(RichText::new(format!("{} × {}", info.size[0], info.size[1])).color(st::MUTED));
                    dot(ui);
                    ui.label(
                        RichText::new(match (info.focus, info.manual) {
                            (None, _) => tr!("kein Fokuspunkt").to_string(),
                            (Some(_), true) => tr!("Fokus: manuell").to_string(),
                            (Some(_), false) => tr!(
                                "Fokus: {mode}",
                                mode = match info.af_mode {
                                    Some(1) => tr!("Einzelpunkt"),
                                    Some(256) => tr!("Zone"),
                                    Some(512) => tr!("Weit/Tracking"),
                                    _ => "AF",
                                }
                            ),
                        })
                        .color(st::MUTED),
                    );
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let help = ui.add(egui::Label::new(RichText::new(tr!("?  Tastenkürzel")).color(st::MUTED)).sense(Sense::click()));
                if help.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.toggle_help(fotocore::help_window::Tab::Shortcuts);
                }
                dot(ui);
                ui.label(
                    RichText::new(format!("{} / {}", if self.view.is_empty() { 0 } else { self.cur + 1 }, self.view.len()))
                        .font(st::semibold(font::BODY))
                        .color(st::TEXT),
                );
                if self.selected.len() > 1 {
                    ui.label(RichText::new(tr!("{n} ausgewählt", n = self.selected.len())).color(st::ACCENT));
                }
                let busy = self.loader.busy();
                if busy > 0 {
                    ui.add(egui::Spinner::new().size(12.0).color(st::MUTED));
                    ui.label(RichText::new(tr!("{busy} in Arbeit", busy)).color(st::FAINT));
                }
                if self.mode != Mode::Persons
                    && let Some(p) = self.faces.scan_progress().filter(|p| !p.finished)
                {
                    let text = if p.total > 0 {
                        tr!("👤 Gesichtersuche {done} / {total}", done = p.done, total = p.total)
                    } else {
                        tr!("👤 Gesichtersuche …").to_string()
                    };
                    let r = ui
                        .add(egui::Label::new(RichText::new(text).color(st::ACCENT)).sense(Sense::click()))
                        .on_hover_text(tr!("{stage} · {n} neue Gesichter – klicken öffnet „Personen“", stage = i18n::t(&p.stage), n = p.faces))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    ui.add(egui::Spinner::new().size(12.0).color(st::ACCENT));
                    if r.clicked() {
                        if self.mode == Mode::Compare {
                            self.leave_compare();
                        }
                        self.mode = Mode::Persons;
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                if let Some((text, tip)) = self.recompute_status() {
                    ui.add(egui::Spinner::new().size(12.0).color(st::ACCENT));
                    ui.label(RichText::new(text).color(st::ACCENT)).on_hover_text(tip);
                }
                let ai = self.ai.progress();
                if ai.running && ai.total > ai.done {
                    // `stage` vergleicht den (deutschen) Wert aus fotofaces, angezeigt wird die Übersetzung
                    let text = if ai.stage == "Bewerten" {
                        tr!("KI-Bewertung {done} / {total}", done = ai.done, total = ai.total)
                    } else {
                        tr!("KI-Bewertung: {stage}", stage = i18n::t(&ai.stage))
                    };
                    let device = if ai.device.is_empty() { tr!("Gerät wird ermittelt") } else { ai.device.as_str() };
                    let mut tip = if ai.secs_per_photo > 0.0 {
                        tr!("Qualität und Schärfe per KI ({device}, {secs} s je Foto).", device, secs = i18n::decimal(ai.secs_per_photo as f64, 2))
                    } else {
                        tr!("Qualität und Schärfe per KI ({device}).", device)
                    };
                    tip += " ";
                    tip += tr!("Läuft mit niedriger Priorität; ausschalten unter ⚙ Einstellungen → „KI-Bewertung“.");
                    if ai.queued > 0 {
                        tip += "\n";
                        tip += &tr!("{n} zur Neuberechnung vorgemerkte Fotos kommen zuerst.", n = ai.queued);
                    }
                    if ai.errors > 0 {
                        tip += "\n";
                        tip += &trn!(ai.errors, "{n} Foto ließ sich nicht bewerten.", "{n} Fotos ließen sich nicht bewerten.");
                    }
                    ui.label(RichText::new(text).color(st::MUTED)).on_hover_text(tip);
                    ui.ctx().request_repaint_after(Duration::from_millis(1000));
                } else if let Some(e) = &ai.error {
                    ui.label(RichText::new(tr!("KI-Bewertung: Fehler")).color(st::REJECT))
                        .on_hover_text(format!("{e}\n{}", tr!("Neuer Versuch in 10 Minuten.")));
                }
                if let Some((t, err, at)) = &self.status {
                    if !*err && at.elapsed() > Duration::from_secs(6) {
                        self.status = None;
                    } else {
                        let c = if *err { st::REJECT } else { st::TEXT };
                        ui.add(egui::Label::new(RichText::new(t.clone()).color(c)).truncate());
                    }
                }
            });
        });
    }

}

fn labels_widget(ui: &mut egui::Ui, l: &Labels, size: f32) {
    ui.label(RichText::new(st::stars(l.rating)).size(size).color(if l.rating > 0 { GOLD } else { st::FAINT }));
    match l.pick {
        Pick::Accepted => {
            ui.label(RichText::new("✔ Pick").color(PICK_GREEN));
        }
        Pick::Rejected => {
            ui.label(RichText::new("✖ Reject").color(REJECT_RED));
        }
        Pick::Pending => {
            ui.label(RichText::new(tr!("? offen")).color(st::MUTED));
        }
        Pick::None => {}
    }
    if l.to_delete {
        ui.label(RichText::new(tr!("🗑 zu löschen")).color(DELETE_PURPLE));
    }
}
