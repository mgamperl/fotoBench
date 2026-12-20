//! Farbmarkierungen (Lightroom-`xmp:Label`, Tasten 6–9) und NSFW-Markierung (Stichwort
//! `nsfw`) samt globalem Schalter „NSFW ausblenden“ (Menü Ansicht).
//!
//! Die Farbe steht neben der Bewertung ([`fotocore::xmp::ColorLabel`]); geschrieben wird sie
//! wie Sterne über den [`crate::writer`], nur mit [`Extra`]. NSFW ist ein gewöhnliches
//! Stichwort – mit ausgeblendeten Ordnern/Alben (`fotocore::hidden`) hat es nichts zu tun.

use std::collections::HashSet;

use eframe::egui::{self, Color32, Pos2, RichText, Sense, Stroke, Vec2};
use fotocore::nsfw;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};
use fotocore::xmp::{ColorLabel, Extra};

use super::App;
use crate::style as st;
use crate::writer;

/// Anzeigefarbe einer Farbmarkierung.
pub(super) fn color32(c: ColorLabel) -> Color32 {
    let [r, g, b] = c.rgb();
    Color32::from_rgb(r, g, b)
}

/// Farbe der NSFW-Plakette.
pub(super) const NSFW_COLOR: Color32 = st::NSFW;

/// Gefüllter Farbpunkt (mit dunklem Rand, damit Gelb auf hellem Grund sichtbar bleibt).
pub(super) fn dot(painter: &egui::Painter, center: Pos2, r: f32, c: ColorLabel) {
    painter.circle(center, r, color32(c), Stroke::new(1.0, st::LABEL_OUTLINE));
}

/// Tastenkürzel einer Farbe (wie Lightroom; Lila hat keine Taste).
pub(super) fn color_key(c: ColorLabel) -> &'static str {
    match c {
        ColorLabel::Red => "6",
        ColorLabel::Yellow => "7",
        ColorLabel::Green => "8",
        ColorLabel::Blue => "9",
        _ => "",
    }
}

/// Reihe anklickbarer Farbpunkte; `current` wird hervorgehoben, „∅“ = keine Farbe.
/// Gibt die angeklickte Farbe zurück (`ColorLabel::None` für „∅“).
pub(super) fn color_picker(ui: &mut egui::Ui, current: Option<ColorLabel>, none_tip: &str, key_tips: bool) -> Option<ColorLabel> {
    let mut clicked = None;
    for c in ColorLabel::ALL.into_iter().chain([ColorLabel::None]) {
        let d = 18.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d + 4.0), Sense::click());
        let sel = current == Some(c);
        let p = ui.painter();
        if sel {
            p.circle_stroke(rect.center(), d / 2.0 + 1.5, Stroke::new(2.0, st::TEXT));
        } else if resp.hovered() {
            p.circle_stroke(rect.center(), d / 2.0 + 1.5, Stroke::new(1.0, st::MUTED));
        }
        if c == ColorLabel::None {
            p.circle_stroke(rect.center(), d / 2.0 - 2.0, Stroke::new(1.0, st::MUTED));
            p.line_segment([rect.center() + Vec2::new(-4.5, 4.5), rect.center() + Vec2::new(4.5, -4.5)], Stroke::new(1.0, st::MUTED));
        } else {
            dot(p, rect.center(), d / 2.0 - 2.0, c);
        }
        let tip = match c {
            ColorLabel::None => none_tip.to_string(),
            c if key_tips && !color_key(c).is_empty() => tr!("{color} (Taste {key})", color = c.name_de(), key = color_key(c)),
            c => c.name_de().to_string(),
        };
        if resp.on_hover_text(tip).clicked() {
            clicked = Some(c);
        }
    }
    clicked
}

impl App {
    /// Farbe der Auswahl setzen; haben schon alle diese Farbe, wird sie entfernt (wie Lightroom).
    pub(super) fn set_color(&mut self, c: ColorLabel) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let all = c != ColorLabel::None && targets.iter().all(|&i| self.groups[i].color == c);
        let new = if all { ColorLabel::None } else { c };
        let mut states = Vec::new();
        for &i in &targets {
            if self.groups[i].color == new {
                continue;
            }
            let old = self.groups[i].color;
            self.groups[i].color = new;
            let g = &self.groups[i];
            states.extend(self.photo_state(i, g.labels, old, &g.keywords));
            self.send_extra(i, Extra { color: Some(new), keywords: Vec::new(), ..Default::default() });
        }
        let what = if new == ColorLabel::None { tr!("Farbe entfernt").to_string() } else { tr!("Farbe {color}", color = new.name_de()) };
        let n = states.len();
        self.log_photos(fotocore::activity::Kind::Color, fotocore::activity::with_count(&what, n), states);
        if self.query.color.is_some() {
            self.refresh_view(None);
        }
        if targets.len() == 1 {
            self.set_status(if new == ColorLabel::None { tr!("Farbe entfernt").to_string() } else { tr!("Farbe {color}", color = new.name_de()) }, false);
        }
    }

    /// NSFW-Markierung der Auswahl umschalten (sind alle markiert, wird sie aufgehoben).
    pub(super) fn toggle_nsfw(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let add = !targets.iter().all(|&i| self.groups[i].nsfw());
        let n = targets.len();
        self.change_keywords(&targets, &[(nsfw::KEYWORD.to_string(), add)]);
        self.set_status(
            match (add, nsfw::hidden()) {
                (true, true) => trn!(n, "Foto als NSFW markiert und ausgeblendet", "{n} Fotos als NSFW markiert und ausgeblendet"),
                (true, false) => trn!(n, "Foto als NSFW markiert", "{n} Fotos als NSFW markiert"),
                (false, _) => trn!(n, "NSFW-Markierung aufgehoben (Foto)", "NSFW-Markierung aufgehoben ({n} Fotos)"),
            },
            false,
        );
    }

    /// Stichwörter der Aufnahmen `targets` ändern (`true` = hinzufügen, `false` = entfernen,
    /// der Reihe nach): Sidecars (`dc:subject`) und Library über den Writer, die Anzeige sofort.
    pub(super) fn change_keywords(&mut self, targets: &[usize], ops: &[(String, bool)]) {
        let ops: Vec<(String, bool)> = ops
            .iter()
            .map(|(k, a)| (k.trim().to_string(), *a))
            .filter(|(k, _)| !k.is_empty() && !k.eq_ignore_ascii_case(fotocore::xmp::TO_DELETE))
            .collect();
        if ops.is_empty() {
            return;
        }
        let mut nsfw_added = false;
        let mut states = Vec::new();
        for &i in targets {
            let g = &mut self.groups[i];
            let before = g.keywords.clone();
            for (k, add) in &ops {
                g.keywords.retain(|x| !x.trim().eq_ignore_ascii_case(k));
                if *add {
                    g.keywords.push(k.clone());
                }
            }
            // gleiche Menge (ohne Rücksicht auf Reihenfolge)? dann nichts schreiben
            let same = before.len() == g.keywords.len() && before.iter().all(|b| g.keywords.iter().any(|k| k == b));
            if same {
                g.keywords = before;
                continue;
            }
            let was = nsfw::is_nsfw(&before);
            let is = g.nsfw();
            if was != is {
                nsfw_added |= is;
                for m in &g.members {
                    let k = m.path.to_string_lossy().to_lowercase();
                    if is {
                        self.nsfw_paths.insert(k);
                    } else {
                        self.nsfw_paths.remove(&k);
                    }
                }
            }
            let g = &self.groups[i];
            states.extend(self.photo_state(i, g.labels, g.color, &before));
            self.send_extra(i, Extra { color: None, keywords: ops.clone(), ..Default::default() });
        }
        let what = ops.iter().map(|(k, add)| format!("{}{k}", if *add { "+" } else { "−" })).collect::<Vec<_>>().join(", ");
        let n = states.len();
        self.log_photos(fotocore::activity::Kind::Keywords, fotocore::activity::with_count(&what, n), states);
        // Vorschläge der Autovervollständigung und des Filters „+ Stichwort“ aktuell halten –
        // beide werden sonst nur beim Neuladen der Seitenleiste aus der Library gelesen, ein
        // eben zum ersten Mal vergebenes Stichwort fehlte dort
        for (k, add) in &ops {
            if !*add {
                continue;
            }
            let hidden_nsfw = nsfw::hidden() && k.trim().eq_ignore_ascii_case(nsfw::KEYWORD);
            if !hidden_nsfw && !self.all_keywords.iter().any(|(x, _)| x.eq_ignore_ascii_case(k)) {
                self.all_keywords.push((k.clone(), 1));
            }
            if !hidden_nsfw && !self.filter_keywords.iter().any(|(x, _)| x.eq_ignore_ascii_case(k)) {
                self.filter_keywords.push((k.clone(), 1));
            }
            fotocore::keywords::remember_recent(&mut self.settings.recent_keywords, k);
            // bewusst wieder vergeben: auch wieder vorschlagen
            self.settings.hidden_keyword_suggestions.retain(|h| !h.trim().eq_ignore_ascii_case(k));
        }
        if ops.iter().any(|(_, add)| *add) {
            self.settings.save();
        }
        if nsfw_added && nsfw::hidden() {
            self.drop_nsfw_textures();
            self.refresh_view(None);
        }
    }

    /// Schreibt Farbe/Stichwort einer Aufnahme (mit ihrer aktuellen Bewertung).
    pub(super) fn send_extra(&mut self, i: usize, extra: Extra) {
        let g = &self.groups[i];
        self.writer.send(writer::Request {
            folder: g.folder.clone(),
            stem: g.stem.clone(),
            exts: g.extensions(),
            jpegs: g.members.iter().filter(|m| m.kind == fotocore::library::Kind::Jpeg).map(|m| m.path.clone()).collect(),
            labels: g.labels,
            extra,
            embed_jpeg: self.settings.embed_jpeg,
        });
    }

    /// „NSFW ausblenden“ ein-/ausschalten (gespeichert in den Einstellungen).
    pub(super) fn set_hide_nsfw(&mut self, on: bool, save: bool) {
        self.settings.hide_nsfw = on;
        if save {
            self.settings.save();
        }
        nsfw::set_hidden(on);
        log::info!("NSFW ausblenden: {on}");
        self.reload_nsfw();
        if on {
            self.drop_nsfw_textures();
        }
        self.reload_albums();
        self.faces.reload_all();
        self.face_cache.clear();
        self.reload_groups(None);
        self.set_status(if on { tr!("NSFW-Fotos ausgeblendet") } else { tr!("NSFW-Fotos werden wieder angezeigt") }, false);
    }

    /// Pfade NSFW-markierter Dateien neu lesen.
    pub(super) fn reload_nsfw(&mut self) {
        self.nsfw_paths = nsfw::paths(&self.lib.conn).unwrap_or_else(|e| {
            log::warn!("NSFW-Markierungen lesen: {e:#}");
            HashSet::new()
        });
    }

    /// Ist die Vorschau dieser Datei gerade auszublenden?
    pub(super) fn nsfw_blocked(&self, path: &std::path::Path) -> bool {
        nsfw::hidden() && !self.nsfw_paths.is_empty() && self.nsfw_paths.contains(&path.to_string_lossy().to_lowercase())
    }

    /// Schon geladene Vorschauen markierter Dateien verwerfen.
    fn drop_nsfw_textures(&mut self) {
        let paths = &self.nsfw_paths;
        self.tex.map.retain(|(p, _), _| !paths.contains(&p.to_string_lossy().to_lowercase()));
    }

    /// Einträge „Farbe“, „Stichwörter“ und „NSFW“ im Kontextmenü eines Fotos.
    pub(super) fn marks_menu(&mut self, ui: &mut egui::Ui, targets: &[usize]) {
        use egui::containers::menu::{MenuConfig, SubMenuButton};
        // Untermenü bleibt beim Tippen und Klicken offen (schließt nur bei Klick daneben)
        let cfg = MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        SubMenuButton::new(tr!("🏷 Stichwörter")).config(cfg).ui(ui, |ui| {
            ui.set_min_width(280.0);
            ui.set_max_width(360.0);
            self.keywords_ui(ui, targets, super::keywords::Where::Menu);
        });
        let colors: Vec<ColorLabel> = targets.iter().map(|&i| self.groups[i].color).collect();
        let same = colors.first().copied().filter(|c| colors.iter().all(|x| x == c));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.label(RichText::new(tr!("Farbe")).color(st::MUTED));
            ui.add_space(space::S);
            if let Some(c) = color_picker(ui, same, tr!("Farbe entfernen"), true) {
                // Klick auf die schon gesetzte Farbe entfernt sie
                self.set_color(c);
                ui.close();
            }
        });
        if ui
            .button(tr!("EXIF-Daten ändern …"))
            .on_hover_text(tr!("Aufnahmedatum (Jahr, fest oder verschieben), Kamera, Objektiv, Titel, Beschreibung, Urheber, Copyright – in der XMP-Sidecar, die Bilddatei bleibt unverändert"))
            .clicked()
        {
            self.open_exif_dialog(targets);
            ui.close();
        }
        // Ansicht → „NSFW-Markierung setzen“ aus: kein Knopf dafür
        if !self.settings.nsfw_controls {
            return;
        }
        let all_nsfw = targets.iter().all(|&i| self.groups[i].nsfw());
        let text = if all_nsfw { tr!("NSFW-Markierung aufheben") } else { tr!("Als NSFW markieren") };
        let tip = tr!("Stichwort „nsfw“ (XMP dc:subject). Mit Ansicht → „NSFW ausblenden“ verschwinden markierte Fotos überall.");
        if ui.add(egui::Button::new(text).selected(all_nsfw)).on_hover_text(tip).clicked() {
            self.toggle_nsfw();
            ui.close();
        }
    }

    /// Abschnitt „Markierung“ in der Info-Spalte.
    pub(super) fn info_marks(&mut self, ui: &mut egui::Ui, gi: usize) {
        let (color, is_nsfw) = (self.groups[gi].color, self.groups[gi].nsfw());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.label(RichText::new(tr!("Farbe")).color(st::MUTED));
            ui.add_space(space::M);
            if let Some(c) = color_picker(ui, Some(color), tr!("keine Farbe"), true) {
                self.set_color(c);
            }
            if color != ColorLabel::None {
                ui.add_space(space::S);
                ui.label(RichText::new(color.name_de()).font(st::body(font::CAPTION)).color(st::MUTED));
            }
        });
        if !self.settings.nsfw_controls {
            return;
        }
        let mut on = is_nsfw;
        if ui
            .checkbox(&mut on, RichText::new("NSFW").color(if is_nsfw { NSFW_COLOR } else { st::TEXT }))
            .on_hover_text(tr!("Stichwort „nsfw“ – mit Ansicht → „NSFW ausblenden“ überall ausgeblendet"))
            .changed()
        {
            self.toggle_nsfw();
        }
    }

    /// Farbfilter in der Filterleiste.
    pub(super) fn color_filter(&mut self, ui: &mut egui::Ui) -> bool {
        // Aufklappliste statt Farbpunkten nebeneinander: braucht in der Filterleiste weniger Platz
        ui.label(RichText::new(tr!("Farbe")).color(st::MUTED));
        let before = self.query.color;
        let name = |c: Option<ColorLabel>| match c {
            None => tr!("alle Farben"),
            Some(ColorLabel::None) => tr!("ohne Farbe"),
            Some(c) => c.name_de(),
        };
        // Punkt bzw. durchgestrichener Kreis vor dem Eintrag
        let mark = |ui: &mut egui::Ui, c: Option<ColorLabel>| {
            let d = font::BODY;
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(d), Sense::hover());
            let p = ui.painter();
            match c {
                Some(ColorLabel::None) => {
                    p.circle_stroke(rect.center(), d / 2.0 - 2.0, Stroke::new(1.0, st::MUTED));
                    let o = d / 2.0 - 3.5;
                    p.line_segment([rect.center() + Vec2::new(-o, o), rect.center() + Vec2::new(o, -o)], Stroke::new(1.0, st::MUTED));
                }
                Some(c) => dot(p, rect.center(), d / 2.0 - 2.0, c),
                None => {}
            }
        };
        let entries: Vec<Option<ColorLabel>> = [None].into_iter().chain(ColorLabel::ALL.into_iter().map(Some)).chain([Some(ColorLabel::None)]).collect();
        egui::ComboBox::from_id_salt("filter-color")
            .width(110.0)
            .selected_text(name(self.query.color))
            .show_ui(ui, |ui| {
                for c in entries {
                    ui.horizontal(|ui| {
                        mark(ui, c);
                        ui.selectable_value(&mut self.query.color, c, name(c));
                    });
                }
            })
            .response
            .on_hover_text(tr!("Nur Fotos mit dieser Farbmarkierung zeigen"));
        if let Some(c) = self.query.color.filter(|c| *c != ColorLabel::None) {
            mark(ui, Some(c));
        }
        self.query.color != before
    }
}
