//! Dialog „EXIF-Daten ändern“ (Kontextmenü eines Fotos, der Auswahl oder eines Ordners):
//! Aufnahmedatum (nur das Jahr, fest setzen oder verschieben – z. B. bei falsch gestellter
//! Kamerauhr), Kamera, Objektiv, Titel, Beschreibung, Urheber und Copyright.
//!
//! Geschrieben wird über den Writer in die XMP-Sidecars ([`fotocore::xmp::Extra`]) und in die
//! Library; die Bilddateien selbst bleiben unverändert. Library-Reihenfolge, Zeitstrahl,
//! Filter und „Umsortieren“ richten sich danach nach den neuen Werten, auch nach einem
//! Neuaufbau der Library (die Sidecar gilt vor dem EXIF).

use std::path::Path;

use eframe::egui::{self, Key, RichText};
use fotocore::album::Query;
use fotocore::theme::{font, space};
use fotocore::xmp::{Extra, MetaField};
use fotocore::{tr, trn};

use super::App;
use crate::db::{self, Group, Source};
use crate::style as st;
use crate::writer;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DateMode {
    Keep,
    Year,
    Set,
    Shift,
}

/// Ein Textfeld des Dialogs: ändern ja/nein, neuer Wert, Hinweis zum bisherigen Wert.
struct FieldEdit {
    field: MetaField,
    on: bool,
    value: String,
    hint: String,
}

/// Zustand des Dialogs.
pub(super) struct ExifDialog {
    /// Aufnahmen beim Öffnen (Stand der Library)
    targets: Vec<Group>,
    /// Woher die Aufnahmen kommen („3 Fotos“, „Ordner … samt Unterordnern“)
    scope: String,
    mode: DateMode,
    year: String,
    date: String,
    time: String,
    shift: [String; 3],
    fields: Vec<FieldEdit>,
    error: Option<String>,
}

/// So viele Beispiele zeigt die Datumsvorschau.
const PREVIEW: usize = 4;
/// Für die Vorbelegung der Textfelder werden höchstens so viele Sidecars gelesen.
const PREFILL: usize = 300;

/// `2019-05-04T10:11:12` → `04.05.2019 10:11`.
fn show(t: &str) -> String {
    match chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S") {
        Ok(d) => d.format("%d.%m.%Y %H:%M").to_string(),
        Err(_) => t.to_string(),
    }
}

/// Gemeinsamer Wert, wenn alle gleich sind.
fn same<'a>(v: &[&'a str]) -> Option<&'a str> {
    v.first().copied().filter(|f| v.iter().all(|x| x == f))
}

fn label(f: MetaField) -> &'static str {
    match f {
        MetaField::Make => tr!("Kamerahersteller"),
        MetaField::Model => tr!("Kameramodell"),
        MetaField::Lens => tr!("Objektiv"),
        MetaField::Title => tr!("Titel"),
        MetaField::Description => tr!("Beschreibung"),
        MetaField::Creator => tr!("Urheber"),
        MetaField::Rights => tr!("Copyright"),
    }
}

/// Neue Aufnahmezeit nach Modus; `Ok(None)` = Datum bleibt, `Err` = Eingabe ungültig.
fn new_taken(d: &ExifDialog, old: &str) -> Result<Option<String>, String> {
    let fmt = "%Y-%m-%dT%H:%M:%S";
    match d.mode {
        DateMode::Keep => Ok(None),
        DateMode::Year => {
            let y: i32 = d.year.trim().parse().ok().filter(|y| (1800..=2200).contains(y)).ok_or_else(|| tr!("Bitte ein Jahr zwischen 1800 und 2200 eingeben.").to_string())?;
            Ok(fotocore::xmp::with_year(old, y))
        }
        DateMode::Set => {
            let date = chrono::NaiveDate::parse_from_str(d.date.trim(), "%d.%m.%Y").map_err(|_| tr!("Datum bitte als TT.MM.JJJJ eingeben.").to_string())?;
            let t = d.time.trim();
            let time = chrono::NaiveTime::parse_from_str(t, "%H:%M:%S")
                .or_else(|_| chrono::NaiveTime::parse_from_str(t, "%H:%M"))
                .map_err(|_| tr!("Uhrzeit bitte als HH:MM oder HH:MM:SS eingeben.").to_string())?;
            let dt = date.and_time(time);
            if !(1800..=2200).contains(&chrono::Datelike::year(&dt)) {
                return Err(tr!("Bitte ein Jahr zwischen 1800 und 2200 eingeben.").to_string());
            }
            Ok(Some(dt.format(fmt).to_string()))
        }
        DateMode::Shift => {
            let mut n = [0i64; 3];
            for (i, s) in d.shift.iter().enumerate() {
                let s = s.trim().trim_start_matches('+');
                n[i] = if s.is_empty() { 0 } else { s.parse().map_err(|_| tr!("Verschieben: nur ganze Zahlen (auch negativ).").to_string())? };
            }
            let delta = chrono::Duration::try_days(n[0])
                .zip(chrono::Duration::try_hours(n[1]))
                .zip(chrono::Duration::try_minutes(n[2]))
                .map(|((a, b), c)| a + b + c)
                .ok_or_else(|| tr!("Verschieben: Wert zu groß.").to_string())?;
            let Some(t) = fotocore::xmp::norm_taken(old).and_then(|t| chrono::NaiveDateTime::parse_from_str(&t, fmt).ok()) else { return Ok(None) };
            Ok(t.checked_add_signed(delta).filter(|t| (1800..=2200).contains(&chrono::Datelike::year(t))).map(|t| t.format(fmt).to_string()))
        }
    }
}

impl App {
    /// Öffnet den Dialog für die Aufnahmen `targets` (Indizes in `groups`).
    pub(super) fn open_exif_dialog(&mut self, targets: &[usize]) {
        let groups: Vec<Group> = targets.iter().filter_map(|&i| self.groups.get(i).cloned()).collect();
        let scope = trn!(groups.len(), "{n} Foto", "{n} Fotos");
        self.open_exif_with(groups, scope);
    }

    /// Öffnet den Dialog für alle Aufnahmen eines Ordners samt Unterordnern.
    pub(super) fn open_exif_folder(&mut self, folder: &Path) {
        match db::load_groups(&self.lib, &Source::Folder(folder.to_path_buf()), &Query::default()) {
            Ok(groups) if groups.is_empty() => self.set_status(tr!("Keine Fotos in diesem Ordner"), true),
            Ok(groups) => {
                let name = folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().to_string());
                let scope = tr!("{what} im Ordner „{name}“ samt Unterordnern", what = trn!(groups.len(), "{n} Foto", "{n} Fotos"), name);
                self.open_exif_with(groups, scope);
            }
            Err(e) => self.set_status(tr!("Ordner lesen: {e}", e = format!("{e:#}")), true),
        }
    }

    fn open_exif_with(&mut self, targets: Vec<Group>, scope: String) {
        // Vorschlag fürs Jahr: das häufigste bisherige
        let mut years: Vec<(String, usize)> = Vec::new();
        for g in &targets {
            if let Some(y) = g.taken.get(..4) {
                match years.iter_mut().find(|(v, _)| v == y) {
                    Some(v) => v.1 += 1,
                    None => years.push((y.to_string(), 1)),
                }
            }
        }
        years.sort_by(|a, b| b.1.cmp(&a.1));
        let year = years.first().map(|(y, _)| y.clone()).unwrap_or_default();
        let first = targets.iter().find_map(|g| chrono::NaiveDateTime::parse_from_str(&g.taken, "%Y-%m-%dT%H:%M:%S").ok());
        let (date, time) = first.map_or_else(Default::default, |t| (t.format("%d.%m.%Y").to_string(), t.format("%H:%M:%S").to_string()));
        // Bisherige Werte aus den Sidecars: gleich überall → vorbelegen, sonst Hinweis
        let metas: Vec<fotocore::xmp::Meta> = targets
            .iter()
            .take(PREFILL)
            .map(|g| fotocore::rating::sidecar_meta(&g.folder, &g.stem, &g.extensions()).map(|(_, m)| m).unwrap_or_default())
            .collect();
        let cameras: Vec<&str> = targets.iter().map(|g| g.camera.as_str()).collect();
        let lenses: Vec<&str> = targets.iter().map(|g| g.lens.as_str()).collect();
        let fields = MetaField::ALL
            .into_iter()
            .map(|f| {
                let vals: Vec<&str> = metas.iter().map(|m| m.get(f)).collect();
                let (value, hint) = match (f, same(&vals)) {
                    (_, Some(v)) if !v.is_empty() => (v.to_string(), String::new()),
                    // Kamera/Objektiv stehen meist nur im EXIF der Datei
                    (MetaField::Make | MetaField::Model, _) => (String::new(), same(&cameras).filter(|c| !c.is_empty()).map_or_else(String::new, |c| tr!("bisher {c}", c).to_string())),
                    (MetaField::Lens, _) => (String::new(), same(&lenses).filter(|c| !c.is_empty()).map_or_else(String::new, |c| tr!("bisher {c}", c).to_string())),
                    (_, Some(_)) => (String::new(), tr!("leer").to_string()),
                    (_, None) => (String::new(), tr!("unterschiedlich").to_string()),
                };
                FieldEdit { field: f, on: false, value, hint }
            })
            .collect();
        self.exif_dialog = Some(ExifDialog { targets, scope, mode: DateMode::Keep, year, date, time, shift: Default::default(), fields, error: None });
    }

    pub(super) fn ui_exif_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.exif_dialog else { return };
        // Datumsänderungen: (Index in targets, alt, neu)
        let mut date_err = None;
        let mut changes: Vec<(usize, String, String)> = Vec::new();
        let mut no_date = 0;
        for (i, g) in d.targets.iter().enumerate() {
            match new_taken(d, &g.taken) {
                Ok(Some(n)) if n != g.taken => changes.push((i, g.taken.clone(), n)),
                Ok(None) if d.mode != DateMode::Keep => no_date += 1,
                Ok(_) => {}
                Err(e) => {
                    date_err = Some(e);
                    break;
                }
            }
        }
        let examples: Vec<String> = changes
            .iter()
            .take(PREVIEW)
            .map(|(i, o, n)| format!("{}:  {} → {}", d.targets[*i].stem, if o.is_empty() { tr!("ohne Datum").to_string() } else { show(o) }, show(n)))
            .collect();
        let n_fields = d.fields.iter().filter(|f| f.on).count();
        let ready = date_err.is_none() && (!changes.is_empty() || n_fields > 0);

        let mut action = 0; // 1 = übernehmen, 2 = abbrechen
        let Some(d) = &mut self.exif_dialog else { return };
        fotocore::ui_kit::dialog(ctx, "exif-dialog", 560.0, false, |ui| {
            ui.label(RichText::new(tr!("EXIF-Daten ändern")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(&d.scope).color(st::MUTED));
            ui.label(RichText::new(tr!("Die neuen Werte stehen in den XMP-Sidecars (Lightroom, digiKam und DxO lesen sie dort), die Bilddateien bleiben unverändert.")).color(st::MUTED));
            ui.add_space(space::M);

            // Aufnahmedatum
            ui.label(RichText::new(tr!("Aufnahmedatum")).font(st::semibold(font::BODY)));
            ui.horizontal_wrapped(|ui| {
                for (m, t, tip) in [
                    (DateMode::Keep, tr!("unverändert"), tr!("Datum und Uhrzeit bleiben")),
                    (DateMode::Year, tr!("Nur das Jahr"), tr!("Für falsch eingestelltes Kamerajahr: Monat, Tag und Uhrzeit bleiben")),
                    (DateMode::Set, tr!("Datum setzen"), tr!("Alle Fotos bekommen dasselbe Datum und dieselbe Uhrzeit – auch Fotos ohne Datum (z. B. Scans)")),
                    (DateMode::Shift, tr!("Zeit verschieben"), tr!("Um Tage, Stunden und Minuten vor oder zurück – für eine falsch gestellte Kamerauhr oder eine andere Zeitzone")),
                ] {
                    ui.radio_value(&mut d.mode, m, t).on_hover_text(tip);
                }
            });
            ui.add_space(space::XS);
            match d.mode {
                DateMode::Keep => {}
                DateMode::Year => {
                    ui.horizontal(|ui| {
                        ui.label(tr!("Neues Jahr"));
                        ui.add(fotocore::ui_kit::text_field(&mut d.year).desired_width(70.0));
                    });
                }
                DateMode::Set => {
                    ui.horizontal(|ui| {
                        ui.label(tr!("Datum"));
                        ui.add(fotocore::ui_kit::text_field(&mut d.date).hint_text(tr!("TT.MM.JJJJ")).desired_width(100.0));
                        ui.add_space(space::S);
                        ui.label(tr!("Uhrzeit"));
                        ui.add(fotocore::ui_kit::text_field(&mut d.time).hint_text(tr!("HH:MM:SS")).desired_width(80.0));
                    });
                }
                DateMode::Shift => {
                    ui.horizontal(|ui| {
                        for (i, t) in [tr!("Tage"), tr!("Stunden"), tr!("Minuten")].into_iter().enumerate() {
                            ui.add(fotocore::ui_kit::text_field(&mut d.shift[i]).hint_text("0").desired_width(50.0)).on_hover_text(tr!("Negative Zahl = zurück"));
                            ui.label(t);
                            ui.add_space(space::S);
                        }
                    });
                }
            }
            if let Some(e) = &date_err {
                ui.label(RichText::new(e).color(st::REJECT));
            } else if d.mode != DateMode::Keep {
                if changes.is_empty() {
                    ui.label(RichText::new(tr!("Das Datum ändert sich bei keinem Foto.")).color(st::MUTED));
                } else {
                    ui.label(trn!(changes.len(), "{n} Foto bekommt ein neues Aufnahmedatum:", "{n} Fotos bekommen ein neues Aufnahmedatum:"));
                    for s in &examples {
                        ui.label(RichText::new(s).font(st::body(font::SMALL)));
                    }
                    if changes.len() > examples.len() {
                        ui.label(RichText::new(tr!("… und {n} weitere", n = changes.len() - examples.len())).color(st::MUTED));
                    }
                }
                if no_date > 0 {
                    ui.label(RichText::new(trn!(no_date, "{n} Foto ohne Aufnahmedatum bleibt unverändert.", "{n} Fotos ohne Aufnahmedatum bleiben unverändert.")).color(st::MUTED));
                }
            }
            ui.add_space(space::M);

            // Weitere Felder: Haken = ändern; Tippen setzt den Haken
            ui.label(RichText::new(tr!("Weitere Angaben")).font(st::semibold(font::BODY)));
            ui.label(RichText::new(tr!("Nur angehakte Felder werden geschrieben; ein leeres angehaktes Feld entfernt den Wert.")).color(st::FAINT).size(font::CAPTION));
            ui.add_space(space::XS);
            egui::Grid::new("exif-fields").num_columns(2).spacing([space::S, space::XS]).show(ui, |ui| {
                for f in &mut d.fields {
                    ui.checkbox(&mut f.on, label(f.field));
                    let edit = if f.field == MetaField::Description {
                        fotocore::ui_kit::text_area(&mut f.value).desired_rows(2)
                    } else {
                        fotocore::ui_kit::text_field(&mut f.value)
                    };
                    let mut edit = edit.desired_width(360.0);
                    if !f.hint.is_empty() {
                        edit = edit.hint_text(&f.hint);
                    }
                    let r = ui.add(edit);
                    if f.field == MetaField::Creator {
                        r.clone().on_hover_text(tr!("Mehrere Urheber mit „;“ trennen"));
                    }
                    if r.changed() {
                        f.on = true;
                    }
                    ui.end_row();
                }
            });
            if let Some(e) = &d.error {
                ui.add_space(space::XS);
                ui.label(RichText::new(e).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.add_enabled(ready, egui::Button::new(RichText::new(tr!("Übernehmen")).strong())).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 if ready => {
                let Some(d) = self.exif_dialog.take() else { return };
                let fields: Vec<(MetaField, String)> = d.fields.iter().filter(|f| f.on).map(|f| (f.field, f.value.trim().to_string())).collect();
                let n = self.apply_exif(&d.targets, &changes, &fields);
                self.set_status(trn!(n, "EXIF-Daten bei {n} Foto geändert", "EXIF-Daten bei {n} Fotos geändert"), false);
            }
            2 => self.exif_dialog = None,
            _ => {}
        }
    }

    /// Schreibt Datum (`changes`: Index in `targets`, alt, neu) und Felder über den Writer und
    /// übernimmt sie sofort in die Anzeige. Gibt die Zahl geänderter Aufnahmen zurück.
    fn apply_exif(&mut self, targets: &[Group], changes: &[(usize, String, String)], fields: &[(MetaField, String)]) -> usize {
        let field = |f: MetaField| fields.iter().find(|(g, _)| *g == f).map(|(_, v)| v.as_str());
        let mut n = 0;
        for (i, g) in targets.iter().enumerate() {
            let taken = changes.iter().find(|(j, _, _)| *j == i).map(|(_, _, t)| t.clone());
            let extra = Extra { taken: taken.clone(), fields: fields.to_vec(), ..Default::default() };
            if extra.is_empty() {
                continue;
            }
            n += 1;
            self.writer.send(writer::Request {
                folder: g.folder.clone(),
                stem: g.stem.clone(),
                exts: g.extensions(),
                jpegs: g.members.iter().filter(|m| m.kind == fotocore::library::Kind::Jpeg).map(|m| m.path.clone()).collect(),
                labels: g.labels,
                extra,
                embed_jpeg: self.settings.embed_jpeg,
            });
            // Anzeige gleich nachziehen (die Library folgt über den Writer)
            let key = g.key();
            if let Some(v) = self.groups.iter_mut().find(|v| v.key() == key) {
                if let Some(t) = taken {
                    v.taken = t;
                }
                if let Some(l) = field(MetaField::Lens).filter(|l| !l.is_empty()) {
                    v.lens = l.to_string();
                }
                if let (Some(mk), Some(md)) = (field(MetaField::Make), field(MetaField::Model))
                    && !md.is_empty()
                {
                    v.camera = fotocore::meta::camera_name(mk, md);
                }
            }
        }
        // Trenner und Zeitstrahl neu aufbauen; die Reihenfolge folgt beim nächsten Laden
        self.timeline_months = None;
        self.refresh_view(None);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(mode: DateMode) -> ExifDialog {
        ExifDialog {
            targets: Vec::new(),
            scope: String::new(),
            mode,
            year: "2019".into(),
            date: "24.12.2001".into(),
            time: "18:30".into(),
            shift: ["1".into(), "-2".into(), "".into()],
            fields: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn date_modes() {
        let old = "2009-05-04T10:11:12";
        assert_eq!(new_taken(&dialog(DateMode::Keep), old), Ok(None));
        assert_eq!(new_taken(&dialog(DateMode::Year), old), Ok(Some("2019-05-04T10:11:12".into())));
        // fest: auch ohne bisheriges Datum
        assert_eq!(new_taken(&dialog(DateMode::Set), ""), Ok(Some("2001-12-24T18:30:00".into())));
        // verschieben: +1 Tag, −2 Stunden; ohne Datum bleibt es
        assert_eq!(new_taken(&dialog(DateMode::Shift), old), Ok(Some("2009-05-05T08:11:12".into())));
        assert_eq!(new_taken(&dialog(DateMode::Shift), ""), Ok(None));
        let mut bad = dialog(DateMode::Set);
        bad.date = "31.02.2001".into();
        assert!(new_taken(&bad, old).is_err());
        let mut bad = dialog(DateMode::Shift);
        bad.shift[2] = "zehn".into();
        assert!(new_taken(&bad, old).is_err());
        let mut bad = dialog(DateMode::Year);
        bad.year = "19".into();
        assert!(new_taken(&bad, old).is_err());
    }
}
