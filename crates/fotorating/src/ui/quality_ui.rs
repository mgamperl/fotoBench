//! Bildqualität in fotoLib (`fotocore::quality`): Indikator auf der Galerie-Kachel (Balken mit
//! Gesamtwert und Serienrang), Tooltip mit Begründung, Abschnitt „QUALITÄT“ in der Info-Spalte
//! und „Serie vergleichen“ (Umschalt+C): alle Fotos der Serie im Vergleichsmodus.
//!
//! Der Rang in der Serie entsteht beim Zeichnen aus den Bewertungen im Speicher
//! (`fotocore::quality::standings`): eine neue Bewertung wirkt sofort, ohne neue
//! Serienberechnung. [`SeriesIndex`] findet die Mitglieder einer Serie unter den Gruppen;
//! Mitglieder außerhalb der Quelle (z. B. von einer Suche ausgeschlossen) kommen einmalig aus
//! der Library.

use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Vec2};
use fotocore::quality::{Lead, Row, SCORE_GOOD, SCORE_POOR, SHAKE_FLAG, SharpSource, Standing, percent};
use fotocore::theme::{font, space};
use fotocore::{i18n, tr};

use super::info::{self, Section};
use super::App;
use super::nav::MAX_COMPARE;
use crate::style as st;

/// Serie → Gruppen der geladenen Quelle, dazu Mitglieder außerhalb der Quelle aus der Library.
pub(crate) struct SeriesIndex {
    /// Zahl der Gruppen beim Aufbau (`usize::MAX` = neu aufbauen)
    built_for: usize,
    members: HashMap<i64, Vec<usize>>,
    /// (Name in Kleinbuchstaben, Wahl-Stufe, Serienwert) je Serie aus der Library
    outside: HashMap<i64, Vec<(String, u8, f32)>>,
}

impl Default for SeriesIndex {
    fn default() -> Self {
        SeriesIndex { built_for: usize::MAX, members: HashMap::new(), outside: HashMap::new() }
    }
}

impl SeriesIndex {
    /// Nach neuen Gruppen oder Messungen neu aufbauen.
    pub(crate) fn invalidate(&mut self) {
        self.built_for = usize::MAX;
    }

    fn rebuild(&mut self, groups: &[crate::db::Group]) {
        self.members.clear();
        self.outside.clear();
        for (i, g) in groups.iter().enumerate() {
            if let Some(s) = g.quality.and_then(|q| q.series) {
                self.members.entry(s.id).or_default().push(i);
            }
        }
        self.built_for = groups.len();
    }

    /// Gruppen der Serie `id`; baut neu auf, wenn der Index nicht mehr passt.
    fn of(&mut self, groups: &[crate::db::Group], id: i64) -> Vec<usize> {
        let fits = |v: &Vec<usize>| v.iter().all(|&i| groups.get(i).and_then(|g| g.quality).and_then(|q| q.series).is_some_and(|s| s.id == id));
        if self.built_for != groups.len() || !self.members.get(&id).is_none_or(fits) {
            self.rebuild(groups);
        }
        self.members.get(&id).cloned().unwrap_or_default()
    }
}

/// Ein Mitglied einer Serie mit Rang: Gruppe (falls geladen), Name, Stand.
pub(super) struct SeriesEntry {
    pub gi: Option<usize>,
    pub stem: String,
    pub standing: Standing,
}

/// Farbe zum Gesamtwert: gut grün, mittel gedämpft, mangelhaft orange.
pub(super) fn quality_color(score: f32) -> Color32 {
    if score >= SCORE_GOOD {
        st::PICK
    } else if score < SCORE_POOR {
        st::WARNING
    } else {
        st::MUTED
    }
}

fn num1(v: f32) -> String {
    i18n::decimal(v as f64, 1)
}

/// Tabelle Bezeichnung / Wert mit Tooltip (Info-Spalte).
fn info_rows(ui: &mut egui::Ui, hidden: &[String], rows: &[(&str, String, &str)]) {
    let rows: Vec<_> = rows.iter().filter(|r| info::row_shown(hidden, Section::Quality, r.0)).collect();
    if rows.is_empty() {
        return;
    }
    egui::Grid::new("info-quality").num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
        for (k, v, tip) in rows {
            info::row_label(ui, Section::Quality, k).on_hover_text(*tip);
            ui.label(RichText::new(v).color(st::TEXT)).on_hover_text(*tip);
            ui.end_row();
        }
    });
}

/// Tooltip: Gesamtwert, Begründung, wichtigste Einzelwerte.
pub(super) fn tooltip(q: &Row) -> String {
    let Some(m) = q.m else {
        return tr!("Qualität: Format nicht messbar").into();
    };
    let score = q.score().unwrap_or(m.score);
    let mut t = tr!("Qualität {score} von 100", score = format!("{score:.0}"));
    t += "\n";
    t += &q.reasons();
    let mut parts = vec![tr!("Schärfe {v} {src}", v = format!("{:.0}", m.sharp), src = m.sharp_src.label())];
    if m.sharp_src != SharpSource::Best {
        parts.push(tr!("schärfster Bereich {v}", v = format!("{:.0}", m.sharp_max)));
    }
    parts.push(tr!("Rauschen {v}", v = num1(m.noise)));
    if let Some(k) = q.ki {
        parts.push(tr!("KI {v}", v = format!("{k:.0}")));
    }
    t += "\n";
    t += &parts.join(" · ");
    t += "\n";
    t += tr!("Gesamtwert = Schärfe abzüglich Über-/Unterbelichtung, Rauschen und Verwacklung (Hilfe: Bildqualität)");
    t
}

/// Satz zum Besten der Serie für Tooltip und Info-Spalte: gewählt, gemessen oder gleichauf.
fn series_note(entries: &[SeriesEntry], gi: usize) -> Option<String> {
    let me = entries.iter().find(|e| e.gi == Some(gi))?;
    let others = |pred: &dyn Fn(&SeriesEntry) -> bool| entries.iter().filter(|e| e.gi != Some(gi) && pred(e)).map(|e| e.stem.clone()).collect::<Vec<_>>().join(", ");
    let s = me.standing;
    Some(match (s.best, s.lead) {
        (true, Lead::Chosen) => tr!("Bestes der Serie: von dir gewählt (Pick, Sterne)").into(),
        (true, Lead::Measured) => tr!("Bestes der Serie: gemessen (schärfer bzw. besser belichtet als die anderen)").into(),
        (true, Lead::Tie) => tr!("Etwa gleich gut wie {names} – selbst wählen (Pick oder Sterne)", names = others(&|e| e.standing.best)),
        (false, Lead::Chosen) => tr!("Bestes der Serie: {names} (von dir gewählt)", names = others(&|e| e.standing.best)),
        (false, Lead::Tie) => tr!("Beste der Serie (gleichauf): {names}", names = others(&|e| e.standing.best)),
        (false, Lead::Measured) => tr!("Bestes der Serie: {names} (gemessen)", names = others(&|e| e.standing.best)),
    })
}

impl App {
    /// Mitglieder der Serie von `gi` mit Rang aus Bewertung und Messung (Reihenfolge nach Name).
    pub(super) fn series_entries(&self, gi: usize) -> Vec<SeriesEntry> {
        let Some(s) = self.groups.get(gi).and_then(|g| g.quality).and_then(|q| q.series) else { return Vec::new() };
        let mut idx = self.series_index.borrow_mut();
        let loaded = idx.of(&self.groups, s.id);
        let mut list: Vec<(Option<usize>, String, u8, f32)> = loaded
            .iter()
            .filter_map(|&i| {
                let g = &self.groups[i];
                let key = g.quality.and_then(|q| q.series)?.key;
                Some((Some(i), g.stem.clone(), fotocore::quality::choice_tier(&g.labels), key))
            })
            .collect();
        if (list.len() as u32) < s.size {
            // Mitglieder außerhalb der Quelle: Bewertung und Serienwert aus der Library (einmal je Aufbau)
            let outside = idx.outside.entry(s.id).or_insert_with(|| match fotocore::quality::series_ranking(&self.lib.conn, s.id) {
                Ok(v) => {
                    // ausgeblendete Aufnahmen nie nennen
                    let hidden = if fotocore::hidden::revealed() { Default::default() } else { fotocore::hidden::Hidden::load(&self.lib.conn).unwrap_or_default() };
                    v.into_iter().filter(|m| !hidden.group_hidden(&m.folder, &m.stem)).map(|m| (m.stem, m.tier, m.key)).collect()
                }
                Err(e) => {
                    log::warn!("Serie lesen: {e:#}");
                    Vec::new()
                }
            });
            for (stem, tier, key) in outside.iter() {
                if !list.iter().any(|l| l.1.eq_ignore_ascii_case(stem)) {
                    list.push((None, stem.clone(), *tier, *key));
                }
            }
        }
        drop(idx);
        list.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
        let st = fotocore::quality::standings(&list.iter().map(|l| (l.2, l.3)).collect::<Vec<_>>());
        list.into_iter().zip(st).map(|(l, standing)| SeriesEntry { gi: l.0, stem: l.1, standing }).collect()
    }

    /// Qualität einer Gruppe mit Rang in der Serie nach den aktuellen Bewertungen.
    pub(super) fn quality_of(&self, gi: usize) -> Option<Row> {
        let mut q = self.groups.get(gi)?.quality?;
        if q.series.is_some() {
            q.standing = self.series_entries(gi).into_iter().find(|e| e.gi == Some(gi)).map(|e| e.standing);
        }
        Some(q)
    }

    /// Qualitätsindikator rechtsbündig vor `rx` (Balken = Gesamtwert, davor ggf. Serienrang
    /// „2/5“ bzw. „≈“ bei gleichauf besten). Gibt die neue linke Kante zurück.
    pub(super) fn quality_badge(&self, ui: &egui::Ui, painter: &egui::Painter, rx: f32, y: f32, gi: usize, pos: usize) -> f32 {
        let Some(q) = self.groups[gi].quality else { return rx };
        let Some(score) = q.score() else { return rx };
        let (w, h) = (18.0, 4.0);
        let bar = Rect::from_min_size(Pos2::new(rx - w, y + 9.0 - h / 2.0), Vec2::new(w, h));
        painter.rect_filled(bar, h / 2.0, st::BORDER);
        painter.rect_filled(Rect::from_min_size(bar.min, Vec2::new(w * (score / 100.0).clamp(0.12, 1.0), h)), h / 2.0, quality_color(score));
        let mut hit = bar.expand2(Vec2::new(3.0, 7.0));
        let mut left = bar.left() - 7.0;
        let mut q = q;
        let mut note = None;
        if q.series.is_some() {
            let entries = self.series_entries(gi);
            q.standing = entries.iter().find(|e| e.gi == Some(gi)).map(|e| e.standing);
            note = series_note(&entries, gi);
        }
        if let Some(s) = q.series_standing() {
            let c = if s.best {
                st::PICK
            } else if s.worse {
                st::WARNING
            } else {
                st::FAINT
            };
            let r = painter.text(Pos2::new(bar.left() - space::XS, y + 9.0), Align2::RIGHT_CENTER, s.short(), FontId::proportional(font::SMALL), c);
            hit = hit.union(r);
            left = r.left() - 7.0;
        }
        let mut tip = tooltip(&q);
        if let Some(n) = note {
            tip += "\n";
            tip += &n;
        }
        if q.series.is_some() {
            tip += "\n";
            tip += tr!("Umschalt+C: alle Fotos der Serie vergleichen");
        }
        ui.interact(hit, ui.scope_id().with(("grid-quality", pos)), Sense::hover()).on_hover_text(tip);
        left
    }

    /// Kurzanzeige für Statuszeile und Vergleich: „Qualität 72“ (bzw. „Qualität 72 · 2/5“).
    pub(super) fn quality_short(&self, gi: usize) -> Option<(String, Color32, String)> {
        let q = self.quality_of(gi)?;
        let score = q.score()?;
        let mut text = tr!("Qualität {score}", score = format!("{score:.0}"));
        if let Some(s) = q.series_standing() {
            text += " · ";
            text += &tr!("Serie {pos}", pos = s.short());
        }
        Some((text, quality_color(score), tooltip(&q)))
    }

    /// Abschnitt „QUALITÄT“ der Info-Spalte: Einzelwerte und „Serie vergleichen“.
    pub(super) fn info_quality(&mut self, ui: &mut egui::Ui, gi: usize) {
        let g = &self.groups[gi];
        if g.video().is_some() {
            return;
        }
        let hidden = self.settings.info_hidden.clone();
        // Szene aus der KI-Berechnung (ein Primärschlüssel-Zugriff, daher je Bild direkt)
        let scene = fotocore::quality_ai::get(&self.lib.conn, &g.folder.to_string_lossy(), &g.stem).ok().flatten().and_then(|r| r.scene);
        let scene_row = scene.map(|s| {
            (
                tr!("Szene"),
                format!("{} ({:.0} %)", fotocore::filter::choice_text(&s.label), s.conf * 100.0),
                tr!("Wahrscheinlichste Szene laut KI-Modell, in Klammern wie sicher es ist (Filter unter „+ Szene (KI)“)"),
            )
        });
        let Some(q) = self.quality_of(gi) else {
            ui.label(RichText::new(tr!("wird gemessen …")).color(st::MUTED));
            info_rows(ui, &hidden, scene_row.as_slice());
            return;
        };
        let Some(m) = q.m else {
            ui.label(RichText::new(tr!("Format nicht messbar")).color(st::MUTED));
            info_rows(ui, &hidden, scene_row.as_slice());
            return;
        };
        let score = q.score().unwrap_or(m.score);
        if info::shown(&hidden, "quality.score") {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{score:.0}")).font(st::semibold(font::BODY + 2.0)).color(quality_color(score)));
                ui.label(RichText::new(tr!("von 100")).color(st::MUTED));
            })
            .response
            .on_hover_text(tr!("Gesamtwert = Schärfe abzüglich Über-/Unterbelichtung, Rauschen und Verwacklung; mit KI-Wert: 60 % gemessen, 40 % KI"));
            let reasons = q.reasons();
            if !reasons.is_empty() {
                ui.add(egui::Label::new(RichText::new(reasons).color(st::TEXT)).wrap());
            }
        }
        ui.add_space(space::XS);
        let sharp = |v: Option<f32>| v.map(|v| format!("{v:.0}")).unwrap_or_else(|| "–".into());
        let mut rows: Vec<(&str, String, &str)> = vec![
            (
                tr!("Schärfe"),
                format!("{:.0} {}", m.sharp, m.sharp_src.label()),
                tr!("Schärfe 0–100 an der Hauptstelle: Gesicht vor Fokuspunkt vor schärfstem Bereich (Kantenbreite, unabhängig vom Kontrast)"),
            ),
            (tr!("am Gesicht"), sharp(m.sharp_face), tr!("Schärfstes der großen erkannten Gesichter")),
            (tr!("am Fokuspunkt"), sharp(m.sharp_focus), tr!("Am Fokuspunkt der Kamera (nur Fuji); – = kein Fokuspunkt oder dort keine Struktur")),
            (tr!("schärfster Bereich"), format!("{:.0}", m.sharp_max), tr!("Schärfstes Feld eines 8×6-Rasters")),
            (tr!("Ausgefressen"), percent(m.clip_hi), tr!("Anteil fast weißer Pixel ohne Zeichnung (ab 1 % Abzug)")),
            (tr!("Abgesoffen"), percent(m.clip_lo), tr!("Anteil fast schwarzer Pixel ohne Zeichnung (ab 3 % Abzug)")),
            (tr!("Helligkeit"), percent(m.brightness), tr!("Mittlere Helligkeit")),
            (tr!("Rauschen"), num1(m.noise), tr!("Geschätztes Rauschen in Helligkeitsstufen (ab 2,5 Abzug, ab 3,5 sichtbar)")),
            (
                tr!("Verwacklung"),
                if m.shake >= SHAKE_FLAG {
                    tr!("ja ({deg}°)", deg = m.shake_dir)
                } else {
                    tr!("nein ({pct} %)", pct = format!("{:.0}", m.shake * 100.0))
                },
                tr!("Sind Kanten in einer Richtung deutlich breiter als quer dazu, wurde die Kamera bewegt (0° = waagrecht)"),
            ),
        ];
        if let Some(k) = q.ki {
            rows.push((tr!("KI-Wert"), format!("{k:.0}"), tr!("Gesamteindruck und Schärfe laut KI-Bewertung (0–100)")));
        }
        rows.extend(scene_row);
        let series_tip = tr!("Aufnahmen derselben Szene kurz hintereinander. Zuerst zählt deine Wahl (Pick ✓, Sterne; abgelehnt und „zu löschen“ \
                          hinten), sonst die Messung; ≈ = die besten liegen nach Messung weniger als 3 Punkte auseinander");
        if let Some(s) = q.series_standing() {
            let how = match (s.best, s.lead) {
                (true, Lead::Chosen) => format!(" · {}", tr!("von dir gewählt")),
                (true, Lead::Measured) => format!(" · {}", tr!("gemessen")),
                (true, Lead::Tie) => format!(" · {}", tr!("≈ gleichauf mit {n}", n = s.ties - 1)),
                (false, _) if s.worse => format!(" · {}", tr!("deutlich schlechter")),
                (false, _) => String::new(),
            };
            rows.push((tr!("Serie"), tr!("{rank}. von {size}", rank = s.rank, size = s.size) + &how, series_tip));
        }
        info_rows(ui, &hidden, &rows);
        let series = q.series.is_some() && info::shown(&hidden, "quality.series");
        if series
            && let Some(n) = series_note(&self.series_entries(gi), gi)
        {
            ui.add(egui::Label::new(RichText::new(n).color(st::MUTED)).wrap());
        }
        if series {
            ui.add_space(space::XS);
            if ui.button(tr!("Serie vergleichen")).on_hover_text(tr!("Alle Fotos dieser Serie im Vergleich nebeneinander (Umschalt+C)")).clicked() {
                self.compare_series();
            }
        }
    }

    /// Fotos der Serie des aktuellen Bilds in der aktuellen Ansicht (Reihenfolge der Ansicht).
    fn series_items(&self, gi: usize) -> Vec<usize> {
        let Some(id) = self.groups[gi].quality.and_then(|q| q.series).map(|s| s.id) else { return Vec::new() };
        self.view.iter().copied().filter(|&i| self.groups[i].quality.and_then(|q| q.series).is_some_and(|s| s.id == id)).collect()
    }

    /// Umschalt+C: alle Fotos der Serie des aktuellen Bilds vergleichen (bei sehr großen Serien
    /// die besten).
    pub(super) fn compare_series(&mut self) {
        let Some(gi) = self.current_idx() else { return };
        let mut items = self.series_items(gi);
        if items.len() < 2 {
            let msg = if self.groups[gi].quality.and_then(|q| q.series).is_some() {
                tr!("Die anderen Fotos der Serie sind in dieser Ansicht ausgeblendet")
            } else {
                tr!("Dieses Foto gehört zu keiner Serie")
            };
            self.set_status(msg, true);
            return;
        }
        if items.len() > MAX_COMPARE {
            // die besten behalten (Rang mit Bewertungen), aktuelles Foto immer dabei, Reihenfolge der Ansicht
            let ranks: HashMap<usize, u32> = self.series_entries(gi).into_iter().filter_map(|e| Some((e.gi?, e.standing.rank))).collect();
            let rank = |i: usize| if i == gi { 0 } else { ranks.get(&i).copied().unwrap_or(u32::MAX) };
            let mut by = items.clone();
            by.sort_by_key(|&i| rank(i));
            by.truncate(MAX_COMPARE);
            items.retain(|i| by.contains(i));
        }
        let n = items.len();
        self.enter_compare_with(items);
        self.set_status(tr!("Serie: {n} Fotos im Vergleich", n), false);
    }
}
