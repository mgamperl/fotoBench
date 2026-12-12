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
    format!("{v:.1}").replace('.', ",")
}

/// Tabelle Bezeichnung / Wert mit Tooltip (Info-Spalte).
fn info_rows(ui: &mut egui::Ui, rows: &[(&str, String, &str)]) {
    if rows.is_empty() {
        return;
    }
    egui::Grid::new("info-quality").num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
        for (k, v, tip) in rows {
            ui.label(RichText::new(*k).color(st::MUTED)).on_hover_text(*tip);
            ui.label(RichText::new(v).color(st::TEXT)).on_hover_text(*tip);
            ui.end_row();
        }
    });
}

/// Tooltip: Gesamtwert, Begründung, wichtigste Einzelwerte.
pub(super) fn tooltip(q: &Row) -> String {
    let Some(m) = q.m else {
        return "Qualität: Format nicht messbar".into();
    };
    let score = q.score().unwrap_or(m.score);
    let mut t = format!("Qualität {score:.0} von 100\n{}", q.reasons());
    let mut parts = vec![format!("Schärfe {:.0} {}", m.sharp, m.sharp_src.label())];
    if m.sharp_src != SharpSource::Best {
        parts.push(format!("schärfster Bereich {:.0}", m.sharp_max));
    }
    parts.push(format!("Rauschen {}", num1(m.noise)));
    if let Some(k) = q.ki {
        parts.push(format!("KI {k:.0}"));
    }
    t += "\n";
    t += &parts.join(" · ");
    t += "\nGesamtwert = Schärfe abzüglich Über-/Unterbelichtung, Rauschen und Verwacklung (Hilfe: Bildqualität)";
    t
}

/// Satz zum Besten der Serie für Tooltip und Info-Spalte: gewählt, gemessen oder gleichauf.
fn series_note(entries: &[SeriesEntry], gi: usize) -> Option<String> {
    let me = entries.iter().find(|e| e.gi == Some(gi))?;
    let others = |pred: &dyn Fn(&SeriesEntry) -> bool| entries.iter().filter(|e| e.gi != Some(gi) && pred(e)).map(|e| e.stem.clone()).collect::<Vec<_>>().join(", ");
    let s = me.standing;
    Some(match (s.best, s.lead) {
        (true, Lead::Chosen) => "Bestes der Serie: von dir gewählt (Pick, Sterne)".into(),
        (true, Lead::Measured) => "Bestes der Serie: gemessen (schärfer bzw. besser belichtet als die anderen)".into(),
        (true, Lead::Tie) => format!("Etwa gleich gut wie {} – selbst wählen (Pick oder Sterne)", others(&|e| e.standing.best)),
        (false, Lead::Chosen) => format!("Bestes der Serie: {} (von dir gewählt)", others(&|e| e.standing.best)),
        (false, Lead::Tie) => format!("Beste der Serie (gleichauf): {}", others(&|e| e.standing.best)),
        (false, Lead::Measured) => format!("Bestes der Serie: {} (gemessen)", others(&|e| e.standing.best)),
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
            tip += "\nUmschalt+C: alle Fotos der Serie vergleichen";
        }
        ui.interact(hit, ui.scope_id().with(("grid-quality", pos)), Sense::hover()).on_hover_text(tip);
        left
    }

    /// Kurzanzeige für Statuszeile und Vergleich: „Qualität 72“ (bzw. „Qualität 72 · 2/5“).
    pub(super) fn quality_short(&self, gi: usize) -> Option<(String, Color32, String)> {
        let q = self.quality_of(gi)?;
        let score = q.score()?;
        let mut text = format!("Qualität {score:.0}");
        if let Some(s) = q.series_standing() {
            text += &format!(" · Serie {}", s.short());
        }
        Some((text, quality_color(score), tooltip(&q)))
    }

    /// Abschnitt „QUALITÄT“ der Info-Spalte: Einzelwerte und „Serie vergleichen“.
    pub(super) fn info_quality(&mut self, ui: &mut egui::Ui, gi: usize) {
        let g = &self.groups[gi];
        if g.video().is_some() {
            return;
        }
        ui.add_space(space::M);
        ui.label(RichText::new("QUALITÄT").font(st::semibold(font::CAPTION + 0.5)).color(st::MUTED));
        ui.separator();
        // Szene aus der KI-Berechnung (ein Primärschlüssel-Zugriff, daher je Bild direkt)
        let scene = fotocore::quality_ai::get(&self.lib.conn, &g.folder.to_string_lossy(), &g.stem).ok().flatten().and_then(|r| r.scene);
        let scene_row = scene.map(|s| {
            (
                "Szene",
                format!("{} ({:.0} %)", s.label, s.conf * 100.0),
                "Wahrscheinlichste Szene laut KI-Modell, in Klammern wie sicher es ist (Filter unter „+ Bilddaten → Szene (KI)“)",
            )
        });
        let Some(q) = self.quality_of(gi) else {
            ui.label(RichText::new("wird gemessen …").color(st::MUTED));
            info_rows(ui, scene_row.as_slice());
            return;
        };
        let Some(m) = q.m else {
            ui.label(RichText::new("Format nicht messbar").color(st::MUTED));
            info_rows(ui, scene_row.as_slice());
            return;
        };
        let score = q.score().unwrap_or(m.score);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{score:.0}")).font(st::semibold(font::BODY + 2.0)).color(quality_color(score)));
            ui.label(RichText::new("von 100").color(st::MUTED));
        })
        .response
        .on_hover_text("Gesamtwert = Schärfe abzüglich Über-/Unterbelichtung, Rauschen und Verwacklung; mit KI-Wert: 60 % gemessen, 40 % KI");
        let reasons = q.reasons();
        if !reasons.is_empty() {
            ui.add(egui::Label::new(RichText::new(reasons).color(st::TEXT)).wrap());
        }
        ui.add_space(space::XS);
        let sharp = |v: Option<f32>| v.map(|v| format!("{v:.0}")).unwrap_or_else(|| "–".into());
        let mut rows: Vec<(&str, String, &str)> = vec![
            ("Schärfe", format!("{:.0} {}", m.sharp, m.sharp_src.label()), "Schärfe 0–100 an der Hauptstelle: Gesicht vor Fokuspunkt vor schärfstem Bereich (Kantenbreite, unabhängig vom Kontrast)"),
            ("am Gesicht", sharp(m.sharp_face), "Schärfstes der großen erkannten Gesichter"),
            ("am Fokuspunkt", sharp(m.sharp_focus), "Am Fokuspunkt der Kamera (nur Fuji); – = kein Fokuspunkt oder dort keine Struktur"),
            ("schärfster Bereich", format!("{:.0}", m.sharp_max), "Schärfstes Feld eines 8×6-Rasters"),
            ("Ausgefressen", percent(m.clip_hi), "Anteil fast weißer Pixel ohne Zeichnung (ab 1 % Abzug)"),
            ("Abgesoffen", percent(m.clip_lo), "Anteil fast schwarzer Pixel ohne Zeichnung (ab 3 % Abzug)"),
            ("Helligkeit", percent(m.brightness), "Mittlere Helligkeit"),
            ("Rauschen", num1(m.noise), "Geschätztes Rauschen in Helligkeitsstufen (ab 2,5 Abzug, ab 3,5 sichtbar)"),
            (
                "Verwacklung",
                if m.shake >= SHAKE_FLAG { format!("ja ({}°)", m.shake_dir) } else { format!("nein ({:.0} %)", m.shake * 100.0) },
                "Sind Kanten in einer Richtung deutlich breiter als quer dazu, wurde die Kamera bewegt (0° = waagrecht)",
            ),
        ];
        if let Some(k) = q.ki {
            rows.push(("KI-Wert", format!("{k:.0}"), "Gesamteindruck und Schärfe laut KI-Bewertung (0–100)"));
        }
        rows.extend(scene_row);
        let series_tip = "Aufnahmen derselben Szene kurz hintereinander. Zuerst zählt deine Wahl (Pick ✓, Sterne; abgelehnt und „zu löschen“ \
                          hinten), sonst die Messung; ≈ = die besten liegen nach Messung weniger als 3 Punkte auseinander";
        if let Some(s) = q.series_standing() {
            let how = match (s.best, s.lead) {
                (true, Lead::Chosen) => " · von dir gewählt".to_string(),
                (true, Lead::Measured) => " · gemessen".to_string(),
                (true, Lead::Tie) => format!(" · ≈ gleichauf mit {}", s.ties - 1),
                (false, _) if s.worse => " · deutlich schlechter".to_string(),
                (false, _) => String::new(),
            };
            rows.push(("Serie", format!("{}. von {}{how}", s.rank, s.size), series_tip));
        }
        info_rows(ui, &rows);
        if q.series.is_some()
            && let Some(n) = series_note(&self.series_entries(gi), gi)
        {
            ui.add(egui::Label::new(RichText::new(n).color(st::MUTED)).wrap());
        }
        if q.series.is_some() {
            ui.add_space(space::XS);
            if ui.button("Serie vergleichen").on_hover_text("Alle Fotos dieser Serie im Vergleich nebeneinander (Umschalt+C)").clicked() {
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
                "Die anderen Fotos der Serie sind in dieser Ansicht ausgeblendet"
            } else {
                "Dieses Foto gehört zu keiner Serie"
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
        self.set_status(format!("Serie: {n} Fotos im Vergleich"), false);
    }
}
