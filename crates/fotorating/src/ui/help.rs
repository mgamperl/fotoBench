//! Hilfe-Fenster (Tastenkürzel), Handbuch öffnen und Begrüßung beim ersten Start.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use fotocore::theme::{font, radius, size, space};
use fotocore::tr;

use crate::style as st;

use super::App;

impl App {
    pub(super) fn ui_help(&mut self, ctx: &egui::Context) {
        let screen = ctx.content_rect();
        let groups: [(&str, &[(&[&str], &str)]); 4] = [
            (
                tr!("Bewerten"),
                &[
                    (&["0", "–", "5"], tr!("Sterne setzen (0 = keine)")),
                    (&["P", "Z"], tr!("Pick an/aus")),
                    (&["X"], tr!("Reject an/aus")),
                    (&["U"], tr!("Flag entfernen")),
                    (&["D"], tr!("„zu löschen“ an/aus (toDelete)")),
                    (&["6", "–", "9"], tr!("Farbe Rot/Gelb/Grün/Blau an/aus")),
                    (&[tr!("Rechtsklick")], tr!("Stichwörter: vergeben, umbenennen, entfernen (auch Info-Spalte)")),
                    (&["A"], tr!("Auto-Weiter an/aus (nach P/X/D; Sterne siehe ⚙)")),
                    (&[tr!("Rechtsklick")], tr!("Menü mit Bewertung und Befehlen")),
                ],
            ),
            (
                tr!("Vergleich"),
                &[
                    (&["C"], tr!("Vergleich an/aus (zurück in die vorige Ansicht)")),
                    (&["⇧", "C"], tr!("Serie des Fotos vergleichen (bestes zuerst)")),
                    (&["←", "→"], tr!("aktives Bild wählen")),
                    (&["↑", "↓"], tr!("aktives Bild austauschen")),
                    (&[tr!("Strg"), "→", "←"], tr!("Bild dazunehmen / letztes weg (2–9)")),
                    (&[tr!("Leertaste")], tr!("alle auf die Bildmitte zoomen ↔ Einpassen")),
                    (&[tr!("Strg"), tr!("Leertaste")], tr!("jedes auf seinen Fokuspunkt zoomen")),
                    (&["L"], tr!("Zoom/Schwenken synchron an/aus")),
                    (&[tr!("Strg")], tr!("+ Doppelklick/Ziehen/Rad: nur dieses Bild")),
                ],
            ),
            (
                tr!("Navigation"),
                &[
                    (&["←", "→"], tr!("vorheriges / nächstes Bild")),
                    (&["↑", "↓"], tr!("Galerie: Zeile hoch / runter")),
                    (&[tr!("Pos1"), tr!("Ende")], tr!("erstes / letztes Bild")),
                    (&[tr!("Bild↑"), tr!("Bild↓")], tr!("seitenweise")),
                    (&[tr!("Strg"), "⇧"], tr!("+ Klick: Mehrfachauswahl")),
                    (&[tr!("Strg"), "A"], tr!("alles auswählen")),
                ],
            ),
            (
                tr!("Ansicht"),
                &[
                    (&["Enter"], tr!("Galerie ↔ Einzelbild")),
                    (&["G", "Esc"], tr!("zurück zur Galerie")),
                    (&[tr!("Leertaste")], tr!("Zoom auf den Fokuspunkt ↔ Einpassen")),
                    (&[tr!("Doppelklick"), tr!("Rad")], tr!("zoomen · Ziehen schwenkt (gezoomt)")),
                    (&[tr!("Rahmen ziehen")], tr!("auf den Ausschnitt zoomen (eingepasst)")),
                    (&[tr!("Klick am Rand")], tr!("Einzelbild: vorheriges / nächstes Bild")),
                    (&["F"], tr!("Fokusquadrat ein/aus")),
                    (&["N"], tr!("Personen (Gesichter) im Einzelbild ein/aus")),
                    (&["I"], tr!("Info: Aufnahmedaten (Brennweite, Belichtung …) ein/aus")),
                    (&["R"], tr!("JPG ↔ RAF (eingebettetes JPEG)")),
                    (&["+", "−"], tr!("Miniaturen größer / kleiner")),
                    (&["?", "F1"], tr!("diese Hilfe")),
                ],
            ),
        ];
        let row_h = 30.0;
        let head_h = 36.0;
        // Spaltenbreiten aus den Texten messen: englische Tastennamen („Double-click“) und
        // Beschreibungen sind teils länger als die deutschen
        let (key_w, text_w) = ctx.fonts_mut(|f| {
            let mut kw = 0.0f32;
            let mut tw = 0.0f32;
            for (_, rows) in groups.iter() {
                for (keys, text) in rows.iter() {
                    let w: f32 = keys
                        .iter()
                        .map(|k| {
                            let g = f.layout_no_wrap(k.to_string(), st::semibold(font::CAPTION), st::TEXT).size().x;
                            if *k == "–" { g + 6.0 } else { (g + space::S * 2.0).max(26.0) + 5.0 }
                        })
                        .sum();
                    kw = kw.max(w);
                    tw = tw.max(f.layout_no_wrap(text.to_string(), FontId::proportional(font::BODY), st::TEXT).size().x);
                }
            }
            (kw, tw)
        });
        let key_col = (key_w + space::M).max(150.0);
        let col_w = (key_col + text_w).max(420.0);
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
            p.text(Pos2::new(card.left() + pad, y), Align2::LEFT_TOP, tr!("Tastenkürzel"), st::semibold(font::TITLE), st::TEXT);
            p.text(Pos2::new(card.right() - pad, y + 4.0), Align2::RIGHT_TOP, tr!("schließen: ?  ·  Esc  ·  Klick"), FontId::proportional(font::CAPTION), st::MUTED);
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
                        p.text(Pos2::new(x0 + key_col, yy + 12.0), Align2::LEFT_CENTER, *text, FontId::proportional(font::BODY), st::TEXT);
                        yy += row_h;
                    }
                    yy += space::M;
                }
            }
            // Fußzeile: wohin die Bewertungen geschrieben werden
            let fy = card.bottom() - pad - 50.0;
            p.line_segment([Pos2::new(card.left() + pad, fy - space::M), Pos2::new(card.right() - pad, fy - space::M)], Stroke::new(1.0, st::BORDER));
            for (k, line) in [
                tr!("Bewertungen stehen in <Name>.xmp neben den Fotos – lesbar für Lightroom, digiKam, DxO und LightCraft."),
                tr!("digiKam: Sidecars „kompatibel mit kommerziellen Programmen“.  Lightroom / LightCraft: „Metadaten aus Datei(en) lesen“."),
            ]
            .iter()
            .enumerate()
            {
                p.text(Pos2::new(card.left() + pad, fy + k as f32 * 22.0), Align2::LEFT_TOP, *line, FontId::proportional(font::CAPTION), st::MUTED);
            }
            // Knopf zur ausführlichen Hilfe (liegt über der Klickfläche zum Schließen)
            let btn = Rect::from_min_size(Pos2::new(card.right() - pad - 260.0, card.top() + pad + 34.0), Vec2::new(260.0, size::CONTROL));
            let manual = ui
                .put(btn, egui::Button::new(RichText::new(tr!("📖 Ausführliche Hilfe im Browser")).color(st::ACCENT)))
                .on_hover_text(tr!("Anleitung mit Bildern zu allen Funktionen (offline)"));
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
            self.set_status(tr!("Hilfe öffnen: {e}", e = format!("{e:#}")), true);
        }
    }

    /// Beim ersten Start: kurzer Willkommensgruß mit Angebot, die Hilfe zu öffnen.
    pub(super) fn ui_welcome(&mut self, ctx: &egui::Context) {
        if !self.welcome {
            return;
        }
        let mut choice = None;
        fotocore::ui_kit::dialog(ctx, "welcome", 460.0, false, |ui| {
            ui.label(RichText::new(tr!("Willkommen bei {app}", app = crate::APP_NAME)).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            ui.label(tr!("Fotos sichten, vergleichen und bewerten – die Bewertungen landen in XMP-Dateien neben den Fotos und sind in Lightroom, digiKam, DxO und LightCraft lesbar."));
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Die Hilfe zeigt mit Bildern, was fotoLib, fotoViewer und fotoSync können. Später jederzeit über „?“ oder ⚙ erreichbar.")).color(st::MUTED));
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("📖 Hilfe öffnen")).color(st::ACCENT)).clicked() {
                    choice = Some(true);
                }
                if ui.button(tr!("Später")).clicked() {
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
