//! Info-Spalte (Taste I): Aufnahmedaten des aktuellen Bilds – Kamera, Objektiv,
//! Brennweite, Blende, Verschlusszeit, ISO … –, Bildqualität (`quality_ui`) sowie Dateien,
//! Abmessungen und Personen;
//! Farbe, NSFW und Stichwörter lassen sich hier auch setzen (für die ganze Auswahl).

use eframe::egui::{self, RichText};
use fotocore::theme::{font, space};

use super::App;
use crate::style as st;

impl App {
    pub(super) fn ui_info(&mut self, ui: &mut egui::Ui) {
        let Some(gi) = self.current_idx() else {
            ui.label(RichText::new("Kein Bild ausgewählt").color(st::MUTED));
            return;
        };
        let g = self.groups[gi].clone();
        // EXIF aus dem JPG (gleiche Daten wie im RAW, schneller lesbar), sonst RAW/PNG
        let src = g.jpeg().or(g.raw()).or(g.display(false)).map(|p| p.to_path_buf());
        let shot = src.as_ref().and_then(|p| self.shooting.entry(p.clone()).or_insert_with(|| fotocore::meta::shooting(p)).clone());
        if self.shooting.len() > 2000 {
            self.shooting.clear();
        }

        egui::ScrollArea::vertical().id_salt("info").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(RichText::new(&g.stem).font(st::semibold(font::BODY + 1.0)).color(st::TEXT));
            ui.add_space(space::S);
            self.info_marks(ui, gi);

            let rows = |ui: &mut egui::Ui, id: &str, rows: &[(&str, String)]| {
                egui::Grid::new(id).num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
                    for (k, v) in rows.iter().filter(|(_, v)| !v.is_empty()) {
                        ui.label(RichText::new(*k).color(st::MUTED));
                        ui.add(egui::Label::new(RichText::new(v).color(st::TEXT)).wrap());
                        ui.end_row();
                    }
                });
            };
            let heading = |ui: &mut egui::Ui, t: &str| {
                ui.add_space(space::M);
                ui.label(RichText::new(t).font(st::semibold(font::CAPTION + 0.5)).color(st::MUTED));
                ui.separator();
            };

            let targets = self.targets();
            let n = targets.len();
            heading(ui, &if n > 1 { format!("STICHWÖRTER ({n} FOTOS)") } else { "STICHWÖRTER".to_string() });
            self.keywords_ui(ui, &targets, super::keywords::Where::Info);
            heading(ui, "AUFNAHME");
            match &shot {
                Some(s) => {
                    // Die wichtigsten Werte groß in einer Zeile, wie im Kamera-Display
                    let big: Vec<&str> = [s.focal.split(" (").next().unwrap_or(""), s.aperture.as_str(), s.shutter.as_str()]
                        .into_iter()
                        .filter(|v| !v.is_empty())
                        .collect();
                    let iso = if s.iso.is_empty() { String::new() } else { format!("ISO {}", s.iso) };
                    let line = big.into_iter().chain((!iso.is_empty()).then_some(iso.as_str())).collect::<Vec<_>>().join("   ");
                    if !line.is_empty() {
                        ui.label(RichText::new(line).font(st::semibold(font::BODY + 2.0)).color(st::TEXT));
                        ui.add_space(space::S);
                    }
                    rows(
                        ui,
                        "info-shot",
                        &[
                            ("Kamera", s.camera.clone()),
                            ("Objektiv", s.lens.clone()),
                            ("Brennweite", s.focal.clone()),
                            ("Blende", s.aperture.clone()),
                            ("Verschluss", s.shutter.clone()),
                            ("ISO", s.iso.clone()),
                            ("Korrektur", s.exposure_comp.clone()),
                            ("Programm", s.program.clone()),
                            ("Messung", s.metering.clone()),
                            ("Weißabgleich", s.white_balance.clone()),
                            ("Blitz", s.flash.clone()),
                            ("Aufgenommen", s.taken.clone()),
                            ("GPS", s.gps.clone()),
                        ],
                    );
                }
                None => {
                    ui.label(RichText::new("Keine Aufnahmedaten (EXIF) gefunden").color(st::MUTED));
                }
            }

            self.info_quality(ui, gi);

            heading(ui, "DATEI");
            let mut file_rows: Vec<(&str, String)> = Vec::new();
            if let Some(info) = self.display_path(gi).and_then(|p| self.infos.get(&p)) {
                let [w, h] = info.size;
                let mp = w as f64 * h as f64 / 1e6;
                file_rows.push(("Abmessungen", format!("{w} × {h} ({mp:.1} MP)").replace('.', ",")));
            }
            // Je Datei Endung und Größe (der Name steht oben)
            let files: Vec<(String, String)> = g
                .members
                .iter()
                .map(|m| {
                    let ext = m.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                    let size = std::fs::metadata(&m.path).map(|md| fotocore::size_text(md.len())).unwrap_or_else(|_| "fehlt".into());
                    (ext, size)
                })
                .collect();
            let mut all: Vec<(&str, String)> = file_rows;
            all.extend(files.iter().map(|(e, s)| (e.as_str(), s.clone())));
            all.push(("Ordner", g.folder.display().to_string()));
            rows(ui, "info-file", &all);

            // Kopfdrehung je Gesicht (größtes zuerst), soweit bekannt
            let mut faces = self.faces_of(gi);
            faces.sort_by(|a, b| (b.face.bx.w * b.face.bx.h).total_cmp(&(a.face.bx.w * a.face.bx.h)));
            let yaw: Vec<String> = faces
                .iter()
                .filter_map(|f| {
                    let deg = f.face.yaw?.round();
                    let who = if f.label == "?" { "" } else { f.label.as_str() };
                    Some(if who.is_empty() { format!("{deg}°") } else { format!("{who} {deg}°") })
                })
                .take(6)
                .collect();
            if !g.persons.is_empty() || !yaw.is_empty() {
                heading(ui, "PERSONEN");
                rows(ui, "info-content", &[("Personen", g.persons.join(", ")), ("Kopfdrehung", yaw.join(", "))]);
                if !yaw.is_empty() {
                    ui.label(RichText::new("Kopfdrehung: 0° = Blick zur Kamera, 90° = Profil (grob geschätzt)").font(st::body(font::SMALL)).color(st::MUTED));
                }
            }
            ui.add_space(space::M);
            ui.label(RichText::new("Taste I blendet diese Spalte aus").font(st::body(font::CAPTION)).color(st::MUTED));
        });
    }
}

