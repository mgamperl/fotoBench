//! Dialog „Aufnahmejahr ändern“ (Kontextmenü eines Fotos bzw. der Auswahl): für Fotos, die
//! mit falsch eingestelltem Kamerajahr aufgenommen wurden. Nur das Jahr wechselt, Monat, Tag
//! und Uhrzeit bleiben. Geschrieben wird über den Writer in die XMP-Sidecars
//! (`exif:DateTimeOriginal`, `photoshop:DateCreated`) und in die Library; die Bilddateien
//! selbst bleiben unverändert. Library-Reihenfolge, Zeitstrahl, Datumsfilter und
//! „Umsortieren“ richten sich danach nach der neuen Zeit.

use eframe::egui::{self, Key, RichText};
use fotocore::theme::{font, space};
use fotocore::tr;
use fotocore::xmp::Extra;

use super::App;
use crate::style as st;

/// Zustand des Dialogs.
pub(super) struct YearDialog {
    /// Aufnahmen (Ordner, Name) beim Öffnen
    targets: Vec<(String, String)>,
    input: String,
    focus: bool,
}

/// So viele Beispiele zeigt der Dialog.
const PREVIEW: usize = 6;

/// `2019-05-04T10:11:12` → `04.05.2019 10:11`.
fn show(t: &str) -> String {
    match chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S") {
        Ok(d) => d.format("%d.%m.%Y %H:%M").to_string(),
        Err(_) => t.to_string(),
    }
}

impl App {
    /// Öffnet den Dialog für `targets` (Indizes in `groups`).
    pub(super) fn open_year_dialog(&mut self, targets: &[usize]) {
        let keys: Vec<(String, String)> = targets.iter().filter_map(|&i| self.groups.get(i)).map(|g| (g.folder.to_string_lossy().to_string(), g.stem.clone())).collect();
        // Vorschlag: das häufigste bisherige Jahr
        let mut years: Vec<(String, usize)> = Vec::new();
        for &i in targets {
            if let Some(y) = self.groups.get(i).and_then(|g| g.taken.get(..4)) {
                match years.iter_mut().find(|(v, _)| v == y) {
                    Some(v) => v.1 += 1,
                    None => years.push((y.to_string(), 1)),
                }
            }
        }
        years.sort_by(|a, b| b.1.cmp(&a.1));
        let input = years.first().map(|(y, _)| y.clone()).unwrap_or_default();
        self.year_dialog = Some(YearDialog { targets: keys, input, focus: true });
    }

    /// Indizes der Dialog-Aufnahmen in den aktuell geladenen Gruppen.
    fn year_targets(&self, keys: &[(String, String)]) -> Vec<usize> {
        keys.iter()
            .filter_map(|(f, s)| self.groups.iter().position(|g| g.folder.to_string_lossy().eq_ignore_ascii_case(f) && g.stem.eq_ignore_ascii_case(s)))
            .collect()
    }

    pub(super) fn ui_year_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.year_dialog else { return };
        let targets = self.year_targets(&d.targets);
        let year: Option<i32> = d.input.trim().parse().ok().filter(|y| (1800..=2200).contains(y));
        // (Index, alt, neu) – ohne Aufnahmedatum fällt eine Aufnahme weg
        let changes: Vec<(usize, String, String)> = targets
            .iter()
            .filter_map(|&i| {
                let old = self.groups[i].taken.clone();
                let new = fotocore::xmp::with_year(&old, year?)?;
                Some((i, old, new))
            })
            .collect();
        let no_date = targets.iter().filter(|&&i| fotocore::xmp::norm_taken(&self.groups[i].taken).is_none()).count();
        let real: Vec<&(usize, String, String)> = changes.iter().filter(|(_, o, n)| o != n).collect();
        let names: Vec<String> = real.iter().take(PREVIEW).map(|(i, o, n)| format!("{}:  {} → {}", self.groups[*i].stem, show(o), show(n))).collect();
        let n_real = real.len();

        let mut action = 0; // 1 = ändern, 2 = abbrechen
        let Some(d) = &mut self.year_dialog else { return };
        fotocore::ui_kit::dialog(ctx, "year-dialog", 460.0, false, |ui| {
            ui.label(RichText::new(tr!("Aufnahmejahr ändern")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(
                RichText::new(tr!("Für Fotos mit falsch eingestelltem Kamerajahr: nur das Jahr ändert sich, Monat, Tag und Uhrzeit bleiben. Die neue Zeit steht in den XMP-Sidecars, die Bilddateien bleiben unverändert."))
                    .color(st::MUTED),
            );
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                ui.label(tr!("Neues Jahr"));
                let r = ui.add(fotocore::ui_kit::text_field(&mut d.input).desired_width(80.0));
                if d.focus {
                    r.request_focus();
                    d.focus = false;
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    action = 1;
                }
            });
            ui.add_space(space::S);
            if year.is_none() {
                ui.label(RichText::new(tr!("Bitte ein Jahr zwischen 1800 und 2200 eingeben.")).color(st::REJECT));
            } else if n_real == 0 {
                ui.label(RichText::new(tr!("Nichts zu ändern – die Fotos haben schon dieses Jahr.")).color(st::MUTED));
            } else {
                ui.label(tr!("{n} Fotos bekommen ein neues Aufnahmedatum:", n = n_real));
                for s in &names {
                    ui.label(RichText::new(s).font(st::body(font::SMALL)));
                }
                if n_real > names.len() {
                    ui.label(RichText::new(tr!("… und {n} weitere", n = n_real - names.len())).color(st::MUTED));
                }
            }
            if no_date > 0 {
                ui.label(RichText::new(tr!("{n} Fotos ohne Aufnahmedatum bleiben unverändert.", n = no_date)).color(st::MUTED));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.add_enabled(n_real > 0, egui::Button::new(RichText::new(tr!("Jahr ändern")).strong())).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 if n_real > 0 => {
                let list: Vec<(usize, String)> = real.iter().map(|(i, _, n)| (*i, n.clone())).collect();
                self.year_dialog = None;
                self.apply_capture_times(&list);
                self.set_status(tr!("Aufnahmejahr bei {n} Fotos geändert", n = list.len()), false);
            }
            2 => self.year_dialog = None,
            _ => {}
        }
    }

    /// Setzt die Aufnahmezeit (`JJJJ-MM-TTTHH:MM:SS`) der Gruppen: sofort in der Anzeige,
    /// über den Writer in Sidecars und Library.
    pub(super) fn apply_capture_times(&mut self, list: &[(usize, String)]) {
        for (i, t) in list {
            let Some(g) = self.groups.get_mut(*i) else { continue };
            g.taken = t.clone();
            self.send_extra(*i, Extra { taken: Some(t.clone()), ..Default::default() });
        }
        // Trenner und Zeitstrahl neu aufbauen; die Reihenfolge folgt beim nächsten Laden
        self.timeline_months = None;
        self.refresh_view(None);
    }
}
