//! Hilfe-Fenster (Tastenkürzel), Handbuch öffnen und Begrüßung beim ersten Start.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use fotocore::theme::{font, radius, size, space};

use crate::style as st;

use super::App;

impl App {
    pub(super) fn ui_help(&mut self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let groups: [(&str, &[(&[&str], &str)]); 4] = [
            (
                "Bewerten",
                &[
                    (&["0", "–", "5"], "Sterne setzen (0 = keine)"),
                    (&["P", "Z"], "Pick an/aus"),
                    (&["X"], "Reject an/aus"),
                    (&["U"], "Flag entfernen"),
                    (&["D"], "„zu löschen“ an/aus (toDelete)"),
                    (&["6", "–", "9"], "Farbe Rot/Gelb/Grün/Blau an/aus"),
                    (&["Rechtsklick"], "Stichwörter: vergeben, umbenennen, entfernen (auch Info-Spalte)"),
                    (&["A"], "Auto-Weiter an/aus (nach P/X/D; Sterne siehe ⚙)"),
                    (&["Rechtsklick"], "Menü mit Bewertung und Befehlen"),
                ],
            ),
            (
                "Vergleich",
                &[
                    (&["C"], "Vergleich an/aus (zurück in die vorige Ansicht)"),
                    (&["⇧", "C"], "Serie des Fotos vergleichen (bestes zuerst)"),
                    (&["←", "→"], "aktives Bild wählen"),
                    (&["↑", "↓"], "aktives Bild austauschen"),
                    (&["Strg", "→", "←"], "Bild dazunehmen / letztes weg (2–9)"),
                    (&["Leertaste"], "alle auf die Bildmitte zoomen ↔ Einpassen"),
                    (&["Strg", "Leertaste"], "jedes auf seinen Fokuspunkt zoomen"),
                    (&["L"], "Zoom/Schwenken synchron an/aus"),
                    (&["Strg"], "+ Doppelklick/Ziehen/Rad: nur dieses Bild"),
                ],
            ),
            (
                "Navigation",
                &[
                    (&["←", "→"], "vorheriges / nächstes Bild"),
                    (&["↑", "↓"], "Galerie: Zeile hoch / runter"),
                    (&["Pos1", "Ende"], "erstes / letztes Bild"),
                    (&["Bild↑", "Bild↓"], "seitenweise"),
                    (&["Strg", "⇧"], "+ Klick: Mehrfachauswahl"),
                    (&["Strg", "A"], "alles auswählen"),
                ],
            ),
            (
                "Ansicht",
                &[
                    (&["Enter"], "Galerie ↔ Einzelbild"),
                    (&["G", "Esc"], "zurück zur Galerie"),
                    (&["Leertaste"], "Zoom auf den Fokuspunkt ↔ Einpassen"),
                    (&["Doppelklick", "Rad"], "zoomen · Ziehen schwenkt (gezoomt)"),
                    (&["Rahmen ziehen"], "auf den Ausschnitt zoomen (eingepasst)"),
                    (&["Klick am Rand"], "Einzelbild: vorheriges / nächstes Bild"),
                    (&["F"], "Fokusquadrat ein/aus"),
                    (&["N"], "Personen (Gesichter) im Einzelbild ein/aus"),
                    (&["I"], "Info: Aufnahmedaten (Brennweite, Belichtung …) ein/aus"),
                    (&["R"], "JPG ↔ RAF (eingebettetes JPEG)"),
                    (&["+", "−"], "Miniaturen größer / kleiner"),
                    (&["?", "F1"], "diese Hilfe"),
                ],
            ),
        ];
        let row_h = 30.0;
        let head_h = 36.0;
        let col_w = 420.0;
        let pad = space::XL + 4.0;
        let col_h = |a: &[usize]| a.iter().map(|&i| head_h + groups[i].1.len() as f32 * row_h + space::M).sum::<f32>();
        let body_h = col_h(&[0, 1]).max(col_h(&[2, 3]));
        let card_size = Vec2::new(col_w * 2.0 + pad * 3.0, body_h + 64.0 + 84.0 + pad);
        let mut close = false;
        let mut open_manual = false;
        egui::Area::new(egui::Id::unique("help-overlay")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            let p = ui.painter();
            p.rect_filled(rect, 0.0, st::scrim());
            let card = Rect::from_center_size(rect.center(), card_size.min(rect.size() - Vec2::splat(24.0)));
            p.add(egui::epaint::RectShape::filled(card.translate(Vec2::new(0.0, 8.0)), radius::LARGE, Color32::from_black_alpha(90)).with_blur_width(30.0));
            p.rect(card, radius::LARGE, st::PANEL, Stroke::new(1.0, st::BORDER), StrokeKind::Inside);
            let p = ui.painter_at(card);
            // Titel
            let mut y = card.top() + pad;
            p.text(Pos2::new(card.left() + pad, y), Align2::LEFT_TOP, "Tastenkürzel", st::semibold(font::TITLE), st::TEXT);
            p.text(Pos2::new(card.right() - pad, y + 4.0), Align2::RIGHT_TOP, "schließen: ?  ·  Esc  ·  Klick", FontId::proportional(font::CAPTION), st::MUTED);
            y += 44.0;
            for (col, idx) in [[0usize, 1], [2, 3]].into_iter().enumerate() {
                let x0 = card.left() + pad + col as f32 * (col_w + pad);
                let mut yy = y;
                for i in idx {
                    let (title, rows) = groups[i];
                    p.text(Pos2::new(x0, yy + 8.0), Align2::LEFT_TOP, title.to_uppercase(), st::semibold(font::SMALL), st::ACCENT);
                    yy += head_h;
                    for (keys, text) in rows.iter() {
                        let mut x = x0;
                        for k in keys.iter() {
                            if *k == "–" {
                                let r = p.text(Pos2::new(x + 2.0, yy + 12.0), Align2::LEFT_CENTER, "–", FontId::proportional(font::BODY), st::MUTED);
                                x = r.right() + 4.0;
                            } else {
                                x += st::keycap(&p, Pos2::new(x, yy), k) + 5.0;
                            }
                        }
                        p.text(Pos2::new(x0 + 150.0, yy + 12.0), Align2::LEFT_CENTER, *text, FontId::proportional(font::BODY), st::TEXT);
                        yy += row_h;
                    }
                    yy += space::M;
                }
            }
            // Fußzeile: wohin die Bewertungen geschrieben werden
            let fy = card.bottom() - pad - 50.0;
            p.line_segment([Pos2::new(card.left() + pad, fy - space::M), Pos2::new(card.right() - pad, fy - space::M)], Stroke::new(1.0, st::BORDER));
            for (k, line) in [
                "Bewertungen stehen in <Name>.xmp neben den Fotos – lesbar für Lightroom, digiKam, DxO und LightCraft.",
                "digiKam: Sidecars „kompatibel mit kommerziellen Programmen“.  Lightroom / LightCraft: „Metadaten aus Datei(en) lesen“.",
            ]
            .iter()
            .enumerate()
            {
                p.text(Pos2::new(card.left() + pad, fy + k as f32 * 22.0), Align2::LEFT_TOP, *line, FontId::proportional(font::CAPTION), st::MUTED);
            }
            // Knopf zur ausführlichen Hilfe (liegt über der Klickfläche zum Schließen)
            let btn = Rect::from_min_size(Pos2::new(card.right() - pad - 260.0, card.top() + pad + 34.0), Vec2::new(260.0, size::CONTROL));
            let manual = ui
                .put(btn, egui::Button::new(RichText::new("📖 Ausführliche Hilfe im Browser").color(st::ACCENT)))
                .on_hover_text("Anleitung mit Bildern zu allen Funktionen (offline)");
            if manual.clicked() {
                open_manual = true;
            } else if resp.clicked() {
                close = true;
            }
        });
        if open_manual {
            self.open_manual();
        }
        if close {
            self.show_help = false;
        }
    }

    /// Ausführliche Hilfe (eingebettete HTML-Seiten) im Standardbrowser öffnen.
    pub(super) fn open_manual(&mut self) {
        if let Err(e) = fotocore::help::open(fotocore::help::Page::Rating) {
            self.set_status(format!("Hilfe öffnen: {e:#}"), true);
        }
    }

    /// Beim ersten Start: kurzer Willkommensgruß mit Angebot, die Hilfe zu öffnen.
    pub(super) fn ui_welcome(&mut self, ctx: &egui::Context) {
        if !self.welcome {
            return;
        }
        let mut choice = None;
        fotocore::ui_kit::dialog(ctx, "welcome", 460.0, false, |ui| {
            ui.label(RichText::new(format!("Willkommen bei {}", crate::APP_NAME)).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            ui.label("Fotos sichten, vergleichen und bewerten – die Bewertungen landen in XMP-Dateien neben den Fotos und sind in Lightroom, digiKam, DxO und LightCraft lesbar.");
            ui.add_space(space::XS);
            ui.label(RichText::new("Die Hilfe zeigt mit Bildern, was fotoLib, fotoViewer und fotoSync können. Später jederzeit über „?“ oder ⚙ erreichbar.").color(st::MUTED));
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("📖 Hilfe öffnen").color(st::ACCENT)).clicked() {
                    choice = Some(true);
                }
                if ui.button("Später").clicked() {
                    choice = Some(false);
                }
            });
        });
        if let Some(open) = choice {
            self.welcome = false;
            if open {
                self.open_manual();
            }
        }
    }
}
