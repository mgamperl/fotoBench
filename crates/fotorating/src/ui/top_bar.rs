//! Leiste oben: Menüs, Reiter, Filter und Suche.

use eframe::egui::{self, RichText, Sense, TextureOptions, Vec2};
use fotocore::theme::{font, size, space};
use fotocore::tr;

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
            if side.on_hover_text(tr!("Quellen ein-/ausblenden")).clicked() {
                self.settings.show_sources = !self.settings.show_sources;
                self.settings.save();
            }
            ui.label(RichText::new(crate::APP_NAME).font(st::semibold(font::BODY + 1.0)).color(st::TEXT));
            ui.add_space(space::M);

            let modes = [
                (tr!("Galerie"), "G"),
                (tr!("Einzelbild"), "Enter"),
                (tr!("Vergleich"), "C"),
                (tr!("Personen"), tr!("Gesichter erkennen und Personen zuordnen")),
                (tr!("Duplikate"), tr!("Doppelte Fotos in der ganzen Library finden")),
                (tr!("Aktivität"), tr!("Verlauf aller Änderungen – mit Rückgängig (Strg+Z)")),
            ];
            let cur = match self.mode {
                Mode::Grid => 0,
                Mode::Loupe => 1,
                Mode::Compare => 2,
                Mode::Persons => 3,
                Mode::Duplicates => 4,
                Mode::Activity => 5,
            };
            match st::segmented(ui, &modes, cur) {
                Some(5) => {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    }
                    self.mode = Mode::Activity;
                }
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
            // Beschriftung nach der RAW-Datei der aktuellen Aufnahme (RAF, NEF, CR3 …)
            let raw = self.current().map(|g| g.raw_label()).unwrap_or_else(|| "RAW".into());
            let raw_hint = tr!("R: im RAW eingebettetes JPEG ({raw})", raw = raw);
            let opts = if video {
                [(tr!("Video"), tr!("R: Video abspielen")), ("PNG", tr!("R: Standbild (PNG gleichen Namens) zeigen"))]
            } else {
                [("JPG", tr!("R: Kamera-JPG")), (raw.as_str(), raw_hint.as_str())]
            };
            if let Some(i) = st::segmented(ui, &opts, self.raw_mode as usize) {
                self.raw_mode = i == 1;
            }
            ui.add_space(space::S);
            let before = self.filter;
            egui::ComboBox::from_id_salt("filter").width(150.0).selected_text(tr!("Filter: {f}", f = self.filter.label())).show_ui(ui, |ui| {
                for f in Filter::CHOICES {
                    ui.selectable_value(&mut self.filter, f, f.label());
                }
            });
            if self.filter != before {
                self.filter_changed();
            }
            let n = self.query_criteria();
            let text = if n > 0 { tr!("Suche ({n})", n) } else { tr!("Suche").to_string() };
            if st::toggle(ui, self.filter_bar || n > 0, &text).on_hover_text(tr!("Strg+F: nach Stichwörtern, Personen, Datum, Kamera … filtern")).clicked() {
                self.filter_bar = !self.filter_bar;
            }
            ui.add_space(space::S);
            if st::toggle(ui, self.settings.auto_advance, tr!("Auto-Weiter")).on_hover_text(tr!("A: nach Pick/Reject/Löschen zum nächsten Bild (nach Sternen: einstellbar unter ⚙)")).clicked() {
                self.settings.auto_advance = !self.settings.auto_advance;
                self.settings.save();
            }
            if st::toggle(ui, self.settings.skip_rejected, tr!("Abgelehnte überspringen"))
                .on_hover_text(tr!("Im Einzelbild beim Blättern Fotos auslassen, die schon abgelehnt (Reject) waren, als du das Einzelbild geöffnet hast. Was du in dieser Runde ablehnst, bleibt erreichbar, bis du zur Galerie zurückgehst."))
                .clicked()
            {
                self.settings.skip_rejected = !self.settings.skip_rejected;
                self.settings.save();
            }
            ui.menu_button(tr!("Ansicht"), |ui| {
                ui.set_min_width(240.0);
                if ui.checkbox(&mut self.settings.show_focus, tr!("Fokusquadrat")).on_hover_text(tr!("Taste F")).changed() {
                    self.settings.save();
                }
                if ui.checkbox(&mut self.settings.show_faces, tr!("Personen (Gesichter mit Namen)")).on_hover_text(tr!("Taste N – im Einzelbild; Klick auf ein Gesicht ordnet zu. Aus: Rahmen erscheint beim Darüberfahren, unbenannte Gesichter lassen sich trotzdem zuordnen")).changed() {
                    self.settings.save();
                }
                if ui.checkbox(&mut self.settings.show_info, tr!("Info (Aufnahmedaten)")).on_hover_text(tr!("Taste I – Kamera, Objektiv, Brennweite, Blende, Verschlusszeit, ISO …")).changed() {
                    self.settings.save();
                }
                if ui.checkbox(&mut self.settings.show_filmstrip, tr!("Filmstreifen")).on_hover_text(tr!("Taste B – Leiste mit den vorigen und nächsten Bildern unter Einzelbild und Vergleich")).changed() {
                    self.settings.save();
                }
                if ui
                    .checkbox(&mut self.settings.show_unnamed, tr!("Unbekannte Gesichter markieren"))
                    .on_hover_text(tr!("Galerie: Fotos mit Gesichtern ohne Namen bekommen in der Symbolzeile unter dem Bild ein Personen-Symbol mit der Anzahl (ohne ignorierte und ausgeblendete kleine Gesichter)"))
                    .changed()
                {
                    self.settings.save();
                }
                ui.separator();
                let div_name = |d: Dividers| match d {
                    Dividers::None => tr!("keine"),
                    Dividers::Day => tr!("pro Tag"),
                    Dividers::Month => tr!("pro Monat"),
                    Dividers::Folder => tr!("pro Unterordner"),
                };
                ui.menu_button(tr!("Trenner: {d}", d = div_name(self.settings.dividers)), |ui| {
                    for (d, tip) in [
                        (Dividers::None, tr!("Fotos ohne Trennzeilen im Raster")),
                        (Dividers::Day, tr!("Vor jedem neuen Aufnahmetag eine Trennzeile, z. B. „Samstag, 7. September 2013“")),
                        (Dividers::Month, tr!("Vor jedem neuen Aufnahmemonat eine Trennzeile, z. B. „September 2013“")),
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
                .on_hover_text(tr!("Galerie nach Aufnahmedatum gliedern: Trennzeilen pro Tag oder Monat. Fotos ohne Datum bilden eine eigene Gruppe. Gibt es nur einen Tag bzw. Monat, erscheint keine Trennzeile."));
                use crate::config::LibraryOrder;
                let order_name = |o: LibraryOrder| match o {
                    LibraryOrder::Newest => tr!("neueste zuerst"),
                    LibraryOrder::Oldest => tr!("älteste zuerst"),
                };
                let mut reorder = false;
                ui.menu_button(tr!("Sortierung: {o}", o = order_name(self.settings.library_order)), |ui| {
                    for (o, tip) in [
                        (LibraryOrder::Newest, tr!("Neueste Aufnahmen oben (Standard)")),
                        (LibraryOrder::Oldest, tr!("Älteste Aufnahmen oben")),
                    ] {
                        if ui.radio(self.settings.library_order == o, order_name(o)).on_hover_text(tip).clicked() {
                            reorder = self.settings.library_order != o;
                            self.settings.library_order = o;
                            self.settings.save();
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text(tr!("Reihenfolge nach Aufnahmezeit in „Alle Fotos“, Suche, Alben und übergeordneten Ordnern (z. B. ein Jahr mit Monatsordnern). Ein Ordner der untersten Ebene zeigt seine Fotos immer der Reihe nach (älteste zuerst)."));
                if ui
                    .checkbox(&mut self.settings.by_subfolder, tr!("Ordner nach Unterordnern gliedern"))
                    .on_hover_text(tr!("Ordneransicht mit Unterordnern: die Fotos Unterordner für Unterordner (Reihenfolge der Unterordner wie unter Sortierung, darin chronologisch), je Unterordner eine Trennzeile – statt alle Fotos nach Datum gemischt"))
                    .changed()
                {
                    self.settings.save();
                    reorder = true;
                }
                if reorder && matches!(self.source, Some(crate::db::Source::All | crate::db::Source::Album(_) | crate::db::Source::Folder(_))) {
                    self.reload_groups(None);
                    self.scroll_to_cur = true;
                }
                ui.separator();
                let mut hide = self.settings.hide_nsfw;
                if ui
                    .checkbox(&mut hide, tr!("NSFW ausblenden"))
                    .on_hover_text(tr!("Als NSFW markierte Fotos (Stichwort „nsfw“, Rechtsklick → „Als NSFW markieren“) überall ausblenden: Galerie, Alben, Personen, Suche, Duplikate"))
                    .changed()
                {
                    self.set_hide_nsfw(hide, true);
                }
                if ui
                    .checkbox(&mut self.settings.nsfw_controls, tr!("NSFW-Markierung setzen"))
                    .on_hover_text(tr!("Bedienelemente zum Markieren als NSFW zeigen: Kontextmenü, Bewertungsleiste im Einzelbild, Info-Spalte. Aus: nur die Knöpfe verschwinden – Markierungen und „NSFW ausblenden“ bleiben, wie sie sind."))
                    .changed()
                {
                    self.settings.save();
                }
                ui.horizontal(|ui| {
                    ui.label(tr!("Hintergrund")).on_hover_text(tr!("Fläche hinter dem Bild in Einzelbild und Vergleich – auch per Rechtsklick neben das Bild"));
                    for b in crate::config::ImageBg::ALL {
                        if ui.selectable_label(self.settings.image_bg == b, b.name_de()).clicked() {
                            self.settings.image_bg = b;
                            self.settings.save();
                        }
                    }
                });
                ui.separator();
                if ui.button(tr!("Library-Statistik …")).on_hover_text(tr!("Umfang, Speicherplatz, Zeitraum, Personen, Orte, Kameras und Bewertungen der ganzen Library")).clicked() {
                    self.open_stats();
                    ui.close();
                }
                if let Some(exe) = super::looks::fujisims()
                    && ui.button(tr!("Fuji-Looks (fujiSims) …")).on_hover_text(tr!("Look-Sammlung öffnen: Rezepte einfügen, Profile C1–C7 aus der Kamera lesen und zurückschreiben")).clicked()
                {
                    if let Err(e) = std::process::Command::new(exe).spawn() {
                        log::warn!("fujiSims starten: {e}");
                    }
                    ui.close();
                }
                if ui.button(tr!("Kaputte Dateien suchen …")).on_hover_text(tr!("Alle Bilder und Videos der Library kurz anlesen und Dateien auflisten, die sich nicht öffnen lassen (leer, nur Nullen, falscher Dateikopf)")).clicked() {
                    self.open_broken();
                    ui.close();
                }
            })
            .response
            .on_hover_text(tr!("Einblendungen im Einzelbild: Fokusquadrat (F), Personen (N), Info (I)"));
            let (marked, in_sel) = self.marked_for_purge();
            if !marked.is_empty()
                && ui
                    .button(RichText::new(tr!("🗑 Vorgemerkte löschen ({n})", n = marked.len())).color(st::REJECT))
                    .on_hover_text(if in_sel {
                        tr!("Zum Löschen vorgemerkte Aufnahmen der Auswahl samt Sidecars in den Papierkorb – mit Rückfrage")
                    } else {
                        tr!("Zum Löschen vorgemerkte Aufnahmen dieser Ansicht samt Sidecars in den Papierkorb – mit Rückfrage")
                    })
                    .clicked()
            {
                self.ask_purge();
            }
            if self.mode == Mode::Compare && st::toggle(ui, self.linked, tr!("Synchron")).on_hover_text(tr!("L: Zoom und Schwenken gemeinsam · mit gehaltener Strg-Taste nur das Bild unter der Maus")).clicked() {
                self.linked = !self.linked;
            }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("?").font(st::semibold(font::BODY))).min_size(Vec2::splat(size::CONTROL))).on_hover_text(tr!("Hilfe: Handbuch, Tastenkürzel (? oder F1), Versionen")).clicked() {
                    self.toggle_help(fotocore::help_window::Tab::Manual);
                }
                // Hinweis auf Programm-Updates (nur wenn es etwas gibt)
                fotocore::ui_kit::update_hint(ui);
                // Einstellungsfenster mit Tabs (Allgemein, Pfade und Speicherorte, Backups), `settings_win.rs`
                if ui
                    .add(egui::Button::new(RichText::new("⚙").size(font::BODY + 2.0)).min_size(Vec2::splat(size::CONTROL)))
                    .on_hover_text(tr!("Einstellungen: Allgemein, Pfade und Speicherorte, Backups"))
                    .clicked()
                {
                    self.open_settings(super::settings_win::Tab::General);
                }
                if ui.button(tr!("+ Ordner")).on_hover_text(tr!("Bestehenden Ordner (z. B. den Katalog) in die Library aufnehmen")).clicked() {
                    if let Some(dir) = rfd::FileDialog::new().set_title(tr!("Ordner zur Library hinzufügen")).pick_folder() {
                        self.start_scan(dir);
                    }
                }
                ui.add_space(space::S);
                if let Some(Source::Folder(dir)) = self.source.clone() {
                    let has_event = dir.file_name().is_some_and(|n| !event::split_name(&n.to_string_lossy()).1.is_empty());
                    if ui
                        .button(if has_event { tr!("Ereignis ändern") } else { tr!("+ Ereignis") })
                        .on_hover_text(tr!("Ereignis an den Ordnernamen anhängen, z. B. 20261206 → 20261206_Weihnachtsmarkt"))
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
