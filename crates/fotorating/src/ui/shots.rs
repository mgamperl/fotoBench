//! Screenshot-Hook `FOTORATING_SHOTS`: nimmt nacheinander alle Ansichten als PNG auf und
//! beendet das Programm (nur für Tests der Oberfläche).

use std::time::{Duration, Instant};

use eframe::egui;
use fotocore::xmp::ColorLabel;

use crate::config::Dividers;
use crate::db::Source;

use super::{App, Mode, View, Filter};

impl App {
    /// Nimmt nacheinander Galerie, Einzelbild, Zoom, Vergleich und Hilfe auf und beendet sich.
    pub(super) fn run_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 20] = [
            "1-galerie", "2-einzelbild", "3-zoom", "4-vergleich", "5-hilfe", "6-suche", "7-entfernen", "8-vorgemerkte-loeschen", "9-album-dynamisch", "10-info",
            "11-farben-nsfw", "12-nsfw-ausgeblendet", "13-einzelbild-farbe", "14-stichwoerter", "15-trenner-tag", "16-trenner-monat",
            "17-einzelbild-klein-grau", "18-einzelbild-leisten-weiss", "19-vergleich-bewerten", "20-galerie-bewerten",
        ];
        let Some(s) = &mut self.shots else { return };
        ctx.request_repaint();
        if !s.taken && s.at.elapsed() > Duration::from_millis(3000) {
            if let Some(name) = NAMES.get(s.step) {
                let path = s.dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
            }
            s.taken = true;
        }
        if s.taken && s.at.elapsed() > Duration::from_millis(4000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                1 => self.mode = Mode::Loupe,
                2 => self.toggle_zoom(),
                3 => {
                    self.toggle_zoom();
                    self.enter_compare();
                }
                4 => {
                    self.leave_compare();
                    self.mode = Mode::Grid;
                    self.help.open_tab(fotocore::help_window::Tab::Shortcuts);
                }
                5 => {
                    self.help.open = false;
                    self.filter_bar = true;
                }
                6 => {
                    // Bestätigungsdialog „Aus Library entfernen“ nur anzeigen (wird nicht ausgeführt)
                    self.filter_bar = false;
                    let folder = match &self.source {
                        Some(Source::Folder(p)) => Some(p.clone()),
                        _ => self.roots.first().cloned(),
                    };
                    if let Some(f) = folder {
                        self.ask_remove_folder(&f);
                    }
                }
                7 => {
                    // Bestätigungsdialog „Vorgemerkte jetzt löschen“ nur anzeigen (wird nie
                    // ausgeführt). Ist nichts vorgemerkt, die ersten drei Aufnahmen nur im
                    // Speicher vormerken – es wird nichts in Sidecars geschrieben.
                    self.remove_dialog = None;
                    if self.marked_for_purge().0.is_empty() {
                        for &i in self.view.iter().take(3) {
                            self.groups[i].labels.to_delete = true;
                        }
                    }
                    self.ask_purge();
                }
                8 => {
                    // Dialog „Dynamisches Album“ mit Pfad/Ereignis/Laufwerk (wird nicht angelegt)
                    self.purge_dialog = None;
                    self.shot_album_dialog();
                }
                9 => {
                    // Einzelbild mit Info-Spalte (Aufnahmedaten)
                    self.album_dialog = None;
                    self.mode = Mode::Loupe;
                    self.settings.show_info = true;
                }
                10 => {
                    // Farbmarkierungen und NSFW nur im Speicher (nichts wird geschrieben):
                    // die ersten fünf Aufnahmen in allen Farben, die sechste als NSFW
                    self.mode = Mode::Grid;
                    self.filter_bar = true;
                    let view = self.view.clone();
                    for (k, &i) in view.iter().take(6).enumerate() {
                        match ColorLabel::ALL.get(k) {
                            Some(&c) => self.groups[i].color = c,
                            None => self.groups[i].keywords.push(fotocore::nsfw::KEYWORD.into()),
                        }
                    }
                    self.cur = 0;
                }
                11 => {
                    // „NSFW ausblenden“ nur für diesen Lauf (nicht gespeichert)
                    self.filter_bar = false;
                    fotocore::nsfw::set_hidden(true);
                    self.refresh_view(None);
                }
                12 => {
                    fotocore::nsfw::set_hidden(self.settings.hide_nsfw);
                    self.refresh_view(None);
                    self.cur = 0;
                    self.mode = Mode::Loupe;
                    self.settings.show_info = true;
                }
                13 => {
                    // Stichwörter für eine Auswahl von drei Fotos, Vorschläge zu „ur“ – nur im
                    // Speicher, es wird nichts geschrieben
                    self.mode = Mode::Grid;
                    for (k, n) in [("Urlaub", 42), ("Urknall", 1), ("Familie", 17), ("Kurpark", 3)] {
                        if !self.all_keywords.iter().any(|(x, _)| x == k) {
                            self.all_keywords.push((k.into(), n));
                        }
                    }
                    self.all_keywords.sort_by(|a, b| b.1.cmp(&a.1));
                    let view: Vec<usize> = self.view.iter().take(3).copied().collect();
                    for (j, &i) in view.iter().enumerate() {
                        let kws = &mut self.groups[i].keywords;
                        kws.push("Familie".into());
                        if j < 2 {
                            kws.push("Urlaub".into());
                        }
                    }
                    self.cur = 0;
                    self.selected = view.into_iter().collect();
                    self.kw_info.input = "ur".into();
                }
                14 => {
                    // Trenner pro Tag bzw. Monat (nur für diesen Lauf, nicht gespeichert):
                    // Suche aus Schritt 8 leeren, alle Fotos öffnen und Farben wie in Schritt 10
                    // nur im Speicher setzen (getönte Kacheln)
                    self.kw_info.input.clear();
                    self.settings.show_info = false;
                    self.settings.dividers = Dividers::Day;
                    self.query = fotocore::album::Query { folder: String::new(), ..Default::default() };
                    self.filter = Filter::All;
                    self.filter_bar = false;
                    self.source = None;
                    self.open(Source::All);
                    let view = self.view.clone();
                    for (k, &i) in view.iter().enumerate() {
                        self.groups[i].color = ColorLabel::ALL.get(k % 8).copied().unwrap_or(ColorLabel::None);
                    }
                    self.cur = 0;
                    self.selected = view.iter().take(2).copied().collect();
                    self.scroll_to_cur = true;
                }
                15 => self.settings.dividers = Dividers::Month,
                16 => {
                    // Einzelbild kleiner als eingepasst auf grauem Grund, Zoomleiste offen
                    // (Einstellungen nur im Speicher)
                    self.settings.dividers = Dividers::None;
                    self.mode = Mode::Loupe;
                    self.settings.show_info = false;
                    self.selected.clear();
                    self.cur = 0;
                    self.settings.image_bg = crate::config::ImageBg::Grey;
                    self.force_overlays = true;
                    self.loupe_view = View { scale: Some(0.06), center: (0.5, 0.5), follow_focus: false };
                }
                17 => {
                    // Weißer Grund, eingepasst, Bewertungs- und Zoomleiste offen
                    self.settings.image_bg = crate::config::ImageBg::White;
                    self.loupe_view = View::default();
                }
                18 => {
                    // Vergleich: Bewertungsleiste des aktiven Bildes offen (Leisten bleiben erzwungen)
                    self.settings.image_bg = crate::config::ImageBg::Dark;
                    self.enter_compare();
                }
                19 => {
                    // Galerie: Sternvorschau und Farbauswahl auf der aktuellen Kachel offen
                    self.leave_compare();
                    self.mode = Mode::Grid;
                    self.cur = 0;
                    self.scroll_to_cur = true;
                }
                n if n >= NAMES.len() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            }
        }
    }
}
