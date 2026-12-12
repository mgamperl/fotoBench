//! Leiste oben: Menüs, Reiter, Filter und Suche.

use eframe::egui::{self, RichText, Sense, TextureOptions, Vec2};
use fotocore::theme::{font, size, space};

use crate::config::Dividers;
use crate::db::Source;
use crate::event;
use crate::style as st;

use super::{App, Mode, Filter};

impl App {
    pub(super) fn ui_top(&mut self, ui: &mut egui::Ui) {
        let logo = self
            .logo
            .get_or_insert_with(|| {
                let n = 64;
                ui.ctx().load_texture("logo", egui::ColorImage::from_rgba_unmultiplied([n, n], &crate::app_logo(n as u32)), TextureOptions::LINEAR)
            })
            .clone();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let side = ui.add(egui::Image::new((logo.id(), Vec2::splat(22.0))).sense(Sense::click()));
            if side.on_hover_text("Quellen ein-/ausblenden").clicked() {
                self.settings.show_sources = !self.settings.show_sources;
                self.settings.save();
            }
            ui.label(RichText::new(crate::APP_NAME).font(st::semibold(font::BODY + 1.0)).color(st::TEXT));
            ui.add_space(space::M);

            let modes = [("Galerie", "G"), ("Einzelbild", "Enter"), ("Vergleich", "C"), ("Personen", "Gesichter erkennen und Personen zuordnen"), ("Duplikate", "Doppelte Fotos in der ganzen Library finden")];
            let cur = match self.mode {
                Mode::Grid => 0,
                Mode::Loupe => 1,
                Mode::Compare => 2,
                Mode::Persons => 3,
                Mode::Duplicates => 4,
            };
            match st::segmented(ui, &modes, cur) {
                Some(4) => {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    }
                    self.mode = Mode::Duplicates;
                    self.open_dups();
                }
                Some(3) => {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    }
                    self.mode = Mode::Persons;
                }
                Some(0) => self.mode = Mode::Grid,
                Some(1) => {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    }
                    self.mode = Mode::Loupe
                }
                Some(2) if self.mode != Mode::Compare => self.enter_compare(),
                _ => {}
            }
            if !self.mode.is_tab() {
            ui.add_space(space::S);
            // Bei Video+PNG heißt derselbe Umschalter „Video | PNG“
            let video = self.current().is_some_and(|g| g.video_still().is_some());
            let opts = if video {
                [("Video", "R: Video abspielen"), ("PNG", "R: Standbild (PNG gleichen Namens) zeigen")]
            } else {
                [("JPG", "R: Kamera-JPG"), ("RAF", "R: im RAF eingebettetes JPEG")]
            };
            if let Some(i) = st::segmented(ui, &opts, self.raw_mode as usize) {
                self.raw_mode = i == 1;
            }
            ui.add_space(space::S);
            let before = self.filter;
            egui::ComboBox::from_id_salt("filter").width(150.0).selected_text(format!("Filter: {}", self.filter.label())).show_ui(ui, |ui| {
                for f in Filter::CHOICES {
                    ui.selectable_value(&mut self.filter, f, f.label());
                }
            });
            if self.filter != before {
                self.filter_changed();
            }
            let n = self.query_criteria();
            let text = if n > 0 { format!("Suche ({n})") } else { "Suche".to_string() };
            if st::toggle(ui, self.filter_bar || n > 0, &text).on_hover_text("Strg+F: nach Stichwörtern, Personen, Datum, Kamera … filtern").clicked() {
                self.filter_bar = !self.filter_bar;
            }
            ui.add_space(space::S);
            if st::toggle(ui, self.settings.auto_advance, "Auto-Weiter").on_hover_text("A: nach Pick/Reject/Löschen zum nächsten Bild (nach Sternen: einstellbar unter ⚙)").clicked() {
                self.settings.auto_advance = !self.settings.auto_advance;
                self.settings.save();
            }
            if st::toggle(ui, self.settings.skip_rejected, "Abgelehnte überspringen")
                .on_hover_text("Im Einzelbild beim Blättern Fotos auslassen, die schon abgelehnt (Reject) waren, als du das Einzelbild geöffnet hast. Was du in dieser Runde ablehnst, bleibt erreichbar, bis du zur Galerie zurückgehst.")
                .clicked()
            {
                self.settings.skip_rejected = !self.settings.skip_rejected;
                self.settings.save();
            }
            ui.menu_button("Ansicht", |ui| {
                ui.set_min_width(240.0);
                if ui.checkbox(&mut self.settings.show_focus, "Fokusquadrat").on_hover_text("Taste F").changed() {
                    self.settings.save();
                }
                if ui.checkbox(&mut self.settings.show_faces, "Personen (Gesichter mit Namen)").on_hover_text("Taste N – im Einzelbild; Klick auf ein Gesicht ordnet zu. Aus: Rahmen erscheint beim Darüberfahren").changed() {
                    self.settings.save();
                }
                if ui.checkbox(&mut self.settings.show_info, "Info (Aufnahmedaten)").on_hover_text("Taste I – Kamera, Objektiv, Brennweite, Blende, Verschlusszeit, ISO …").changed() {
                    self.settings.save();
                }
                ui.separator();
                let div_name = |d: Dividers| match d {
                    Dividers::None => "keine",
                    Dividers::Day => "pro Tag",
                    Dividers::Month => "pro Monat",
                };
                ui.menu_button(format!("Trenner: {}", div_name(self.settings.dividers)), |ui| {
                    for (d, tip) in [
                        (Dividers::None, "Fotos ohne Trennzeilen im Raster"),
                        (Dividers::Day, "Vor jedem neuen Aufnahmetag eine Trennzeile, z. B. „Samstag, 7. September 2013“"),
                        (Dividers::Month, "Vor jedem neuen Aufnahmemonat eine Trennzeile, z. B. „September 2013“"),
                    ] {
                        if ui.radio(self.settings.dividers == d, div_name(d)).on_hover_text(tip).clicked() {
                            self.settings.dividers = d;
                            self.settings.save();
                            self.scroll_to_cur = true;
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text("Galerie nach Aufnahmedatum gliedern: Trennzeilen pro Tag oder Monat. Fotos ohne Datum bilden eine eigene Gruppe. Gibt es nur einen Tag bzw. Monat, erscheint keine Trennzeile.");
                ui.separator();
                let mut hide = self.settings.hide_nsfw;
                if ui
                    .checkbox(&mut hide, "NSFW ausblenden")
                    .on_hover_text("Als NSFW markierte Fotos (Stichwort „nsfw“, Rechtsklick → „Als NSFW markieren“) überall ausblenden: Galerie, Alben, Personen, Suche, Duplikate")
                    .changed()
                {
                    self.set_hide_nsfw(hide, true);
                }
                if ui
                    .checkbox(&mut self.settings.nsfw_controls, "NSFW-Markierung setzen")
                    .on_hover_text("Bedienelemente zum Markieren als NSFW zeigen: Kontextmenü, Bewertungsleiste im Einzelbild, Info-Spalte. Aus: nur die Knöpfe verschwinden – Markierungen und „NSFW ausblenden“ bleiben, wie sie sind.")
                    .changed()
                {
                    self.settings.save();
                }
                ui.horizontal(|ui| {
                    ui.label("Hintergrund").on_hover_text("Fläche hinter dem Bild in Einzelbild und Vergleich – auch per Rechtsklick neben das Bild");
                    for b in crate::config::ImageBg::ALL {
                        if ui.selectable_label(self.settings.image_bg == b, b.name_de()).clicked() {
                            self.settings.image_bg = b;
                            self.settings.save();
                        }
                    }
                });
                ui.separator();
                if ui.button("Library-Statistik …").on_hover_text("Umfang, Speicherplatz, Zeitraum, Personen, Orte, Kameras und Bewertungen der ganzen Library").clicked() {
                    self.open_stats();
                    ui.close();
                }
                if ui.button("Kaputte Dateien suchen …").on_hover_text("Alle Bilder und Videos der Library kurz anlesen und Dateien auflisten, die sich nicht öffnen lassen (leer, nur Nullen, falscher Dateikopf)").clicked() {
                    self.open_broken();
                    ui.close();
                }
            })
            .response
            .on_hover_text("Einblendungen im Einzelbild: Fokusquadrat (F), Personen (N), Info (I)");
            let (marked, in_sel) = self.marked_for_purge();
            if !marked.is_empty()
                && ui
                    .button(RichText::new(format!("🗑 Vorgemerkte löschen ({})", marked.len())).color(st::REJECT))
                    .on_hover_text(if in_sel {
                        "Zum Löschen vorgemerkte Aufnahmen der Auswahl samt Sidecars in den Papierkorb – mit Rückfrage"
                    } else {
                        "Zum Löschen vorgemerkte Aufnahmen dieser Ansicht samt Sidecars in den Papierkorb – mit Rückfrage"
                    })
                    .clicked()
            {
                self.ask_purge();
            }
            if self.mode == Mode::Compare && st::toggle(ui, self.linked, "Synchron").on_hover_text("L: Zoom und Schwenken gemeinsam · mit gehaltener Strg-Taste nur das Bild unter der Maus").clicked() {
                self.linked = !self.linked;
            }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("?").font(st::semibold(font::BODY))).min_size(Vec2::splat(size::CONTROL))).on_hover_text("Tastenkürzel (? oder F1)").clicked() {
                    self.show_help = !self.show_help;
                }
                // Hinweis auf Programm-Updates (nur wenn es etwas gibt)
                fotocore::ui_kit::update_hint(ui);
                // Einstellungsfenster mit Tabs (Allgemein, Pfade und Speicherorte, Backups), `settings_win.rs`
                if ui
                    .add(egui::Button::new(RichText::new("⚙").size(font::BODY + 2.0)).min_size(Vec2::splat(size::CONTROL)))
                    .on_hover_text("Einstellungen: Allgemein, Pfade und Speicherorte, Backups")
                    .clicked()
                {
                    self.open_settings(super::settings_win::Tab::General);
                }
                if ui.button("+ Ordner").on_hover_text("Bestehenden Ordner (z. B. den Katalog) in die Library aufnehmen").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().set_title("Ordner zur Library hinzufügen").pick_folder() {
                        self.start_scan(dir);
                    }
                }
                ui.add_space(space::S);
                if let Some(Source::Folder(dir)) = self.source.clone() {
                    let has_event = dir.file_name().is_some_and(|n| !event::split_name(&n.to_string_lossy()).1.is_empty());
                    if ui
                        .button(if has_event { "Ereignis ändern" } else { "+ Ereignis" })
                        .on_hover_text("Ereignis an den Ordnernamen anhängen, z. B. 20261206 → 20261206_Weihnachtsmarkt")
                        .clicked()
                    {
                        self.open_event_dialog(&dir);
                    }
                }
                ui.add(egui::Label::new(RichText::new(&self.title).color(st::MUTED)).truncate());
            });
        });
    }
}
