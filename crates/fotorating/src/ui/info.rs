//! Info-Spalte (Taste I): Aufnahmedaten des aktuellen Bilds – Kamera, Objektiv,
//! Brennweite, Blende, Verschlusszeit, ISO … –, Bildqualität (`quality_ui`) sowie Dateien,
//! Abmessungen und Personen;
//! Farbe, NSFW und Stichwörter lassen sich hier auch setzen (für die ganze Auswahl).
//!
//! Die Abschnitte lassen sich mit den Pfeilen in ihrer Überschrift (oder per Rechtsklick darauf)
//! verschieben; die Reihenfolge steht in den Einstellungen (`info_order`).

use eframe::egui::{self, RichText, Sense, Vec2};
use fotocore::theme::{font, space};
use fotocore::i18n::{self, Lang};
use fotocore::tr;

use super::App;
use crate::style as st;

/// Verschiebbarer Abschnitt der Info-Spalte (Name und Markierungen bleiben immer oben).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Keywords,
    Shot,
    Look,
    Quality,
    File,
    Persons,
}

impl Section {
    /// Standard-Reihenfolge
    const ALL: [Section; 6] = [Section::Keywords, Section::Shot, Section::Look, Section::Quality, Section::File, Section::Persons];

    /// Schlüssel in den Einstellungen
    fn key(self) -> &'static str {
        match self {
            Section::Keywords => "keywords",
            Section::Shot => "shot",
            Section::Look => "look",
            Section::Quality => "quality",
            Section::File => "file",
            Section::Persons => "persons",
        }
    }
}

/// Gespeicherte Reihenfolge als vollständige Liste: Unbekanntes und Doppeltes fällt weg,
/// fehlende Abschnitte (aus neueren Versionen) kommen hinter ihren Vorgänger im Standard.
fn section_order(saved: &[String]) -> Vec<Section> {
    let mut v: Vec<Section> = Vec::new();
    for k in saved {
        if let Some(s) = Section::ALL.into_iter().find(|s| s.key() == k)
            && !v.contains(&s)
        {
            v.push(s);
        }
    }
    for (i, s) in Section::ALL.into_iter().enumerate() {
        if !v.contains(&s) {
            let at = i.checked_sub(1).and_then(|p| v.iter().position(|x| *x == Section::ALL[p])).map_or(0, |p| p + 1);
            v.insert(at, s);
        }
    }
    v
}

/// Verschiebt `s` über den nächsten sichtbaren Nachbarn hinweg. Abschnitte, die das aktuelle
/// Bild nicht hat (z. B. Fuji-Look bei anderen Kameras), zählen dabei nicht als Schritt.
fn move_section(order: &mut Vec<Section>, visible: &[Section], s: Section, up: bool) {
    let Some(i) = visible.iter().position(|x| *x == s) else { return };
    let Some(&other) = (if up { i.checked_sub(1).and_then(|k| visible.get(k)) } else { visible.get(i + 1) }) else { return };
    order.retain(|x| *x != s);
    if let Some(at) = order.iter().position(|x| *x == other) {
        order.insert(if up { at } else { at + 1 }, s);
    }
}

#[derive(Clone, Copy)]
enum Action {
    Up,
    Down,
    Reset,
}

/// Überschrift eines Abschnitts mit Pfeilen zum Verschieben. Belegt genau die vorhandene
/// Breite (langer Text wird abgeschnitten), sonst zöge sie die Info-Spalte auf.
fn section_heading(ui: &mut egui::Ui, s: Section, text: &str, first: bool, last: bool, follow: bool) -> Option<Action> {
    let mut action = None;
    ui.add_space(space::M);
    let side = font::CAPTION + space::S;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), side), Sense::click());
    if follow {
        // Gerade verschoben: im Blick behalten
        ui.scroll_to_rect(rect, None);
    }
    let arrows = egui::Rect::from_min_max(egui::pos2(rect.right() - 2.0 * side, rect.top()), rect.max);
    let galley = ui.painter().layout_no_wrap(text.to_string(), st::semibold(font::CAPTION + 0.5), st::MUTED);
    let clip = rect.with_max_x(arrows.left()).intersect(ui.clip_rect());
    ui.painter().with_clip_rect(clip).galley(egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, st::MUTED);
    for (up, off, x) in [(true, first, arrows.left()), (false, last, arrows.left() + side)] {
        let r = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::splat(side));
        let b = ui.interact(r, ui.scope_id().with(("info-section", s.key(), up)), if off { Sense::hover() } else { Sense::click() });
        let color = if off {
            st::FAINT.gamma_multiply(0.4)
        } else if b.hovered() {
            st::TEXT
        } else {
            st::FAINT
        };
        // Pfeil zeichnen: nicht jede Schrift hat passende Zeichen
        let (c, w) = (r.center(), side * 0.2);
        let d = if up { -w * 0.5 } else { w * 0.5 };
        let line = vec![c + Vec2::new(-w, -d), c + Vec2::new(0.0, d), c + Vec2::new(w, -d)];
        ui.painter().add(egui::Shape::line(line, egui::Stroke::new(1.5, color)));
        if !off {
            let b = b.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if up { tr!("Abschnitt nach oben schieben") } else { tr!("Abschnitt nach unten schieben") });
            if b.clicked() {
                action = Some(if up { Action::Up } else { Action::Down });
            }
        }
    }
    resp.context_menu(|ui| {
        for (off, label, a) in [(first, tr!("Nach oben"), Action::Up), (last, tr!("Nach unten"), Action::Down), (false, tr!("Standard-Reihenfolge"), Action::Reset)] {
            if ui.add_enabled(!off, egui::Button::new(label)).clicked() {
                action = Some(a);
                ui.close();
            }
        }
    });
    ui.separator();
    action
}

impl App {
    pub(super) fn ui_info(&mut self, ui: &mut egui::Ui) {
        let Some(gi) = self.current_idx() else {
            ui.label(RichText::new(tr!("Kein Bild ausgewählt")).color(st::MUTED));
            return;
        };
        let g = self.groups[gi].clone();
        // EXIF aus dem JPG (gleiche Daten wie im RAW, schneller lesbar), sonst RAW/PNG
        let src = g.jpeg().or(g.raw()).or(g.display(false)).map(|p| p.to_path_buf());
        let shot = src.as_ref().and_then(|p| self.shooting.entry(p.clone()).or_insert_with(|| fotocore::meta::shooting(p)).clone());
        if self.shooting.len() > 2000 {
            self.shooting.clear();
        }

        egui::ScrollArea::vertical().id_salt("info").auto_shrink([false, false]).show(ui, |ui| {
            ui.label(RichText::new(&g.stem).font(st::semibold(font::BODY + 1.0)).color(st::TEXT));
            ui.add_space(space::S);
            self.info_marks(ui, gi);

            let rows = |ui: &mut egui::Ui, id: &str, rows: &[(&str, String)]| {
                egui::Grid::new(id).num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
                    for (k, v) in rows.iter().filter(|(_, v)| !v.is_empty()) {
                        ui.label(RichText::new(*k).color(st::MUTED));
                        ui.add(egui::Label::new(RichText::new(v).color(st::TEXT)).wrap());
                        ui.end_row();
                    }
                });
            };
            // Kopfdrehung je Gesicht (größtes zuerst), soweit bekannt
            let mut faces = self.faces_of(gi);
            faces.sort_by(|a, b| (b.face.bx.w * b.face.bx.h).total_cmp(&(a.face.bx.w * a.face.bx.h)));
            let yaw: Vec<String> = faces
                .iter()
                .filter_map(|f| {
                    let deg = f.face.yaw?.round();
                    let who = if f.label == "?" { "" } else { f.label.as_str() };
                    Some(if who.is_empty() { format!("{deg}°") } else { format!("{who} {deg}°") })
                })
                .take(6)
                .collect();
            let targets = self.targets();
            let n = targets.len();
            let look = shot.as_ref().and_then(|s| s.look.as_ref());
            let mut order = section_order(&self.settings.info_order);
            let visible: Vec<Section> = order
                .iter()
                .copied()
                .filter(|s| match s {
                    Section::Look => look.is_some(),
                    Section::Quality => g.video().is_none(),
                    Section::Persons => !g.persons.is_empty() || !yaw.is_empty(),
                    _ => true,
                })
                .collect();
            let moved_id = egui::Id::unique("info-section-moved");
            let moved = ui.data_mut(|d| d.remove_temp::<&'static str>(moved_id));
            let mut action = None;
            for (i, &section) in visible.iter().enumerate() {
                let title = match section {
                    Section::Keywords if n > 1 => tr!("STICHWÖRTER ({n} FOTOS)", n),
                    Section::Keywords => tr!("STICHWÖRTER").to_string(),
                    Section::Shot => tr!("AUFNAHME").to_string(),
                    Section::Look => tr!("FUJI-LOOK").to_string(),
                    Section::Quality => tr!("QUALITÄT").to_string(),
                    Section::File => tr!("DATEI").to_string(),
                    Section::Persons => tr!("PERSONEN").to_string(),
                };
                if let Some(a) = section_heading(ui, section, &title, i == 0, i + 1 == visible.len(), moved == Some(section.key())) {
                    action = Some((section, a));
                }
                match section {
                    Section::Keywords => self.keywords_ui(ui, &targets, super::keywords::Where::Info),
                    Section::Shot => {
                        // Geänderte Aufnahmezeit (Sidecar, „EXIF-Daten ändern“) vor der Kamerazeit zeigen
                        let lib_taken = chrono::NaiveDateTime::parse_from_str(&g.taken, "%Y-%m-%dT%H:%M:%S").ok().map(|d| {
                            if fotocore::i18n::lang() == fotocore::i18n::Lang::De { d.format("%d.%m.%Y %H:%M:%S").to_string() } else { d.format("%Y-%m-%d %H:%M:%S").to_string() }
                        });
                        let taken_text = |exif: &str| match &lib_taken {
                            Some(t) if !exif.is_empty() && t != exif => tr!("{t} (geändert, Kamera: {exif})", t, exif),
                            _ => exif.to_string(),
                        };
                        match &shot {
                            Some(s) => {
                                // Die wichtigsten Werte groß in einer Zeile, wie im Kamera-Display
                                let big: Vec<&str> = [s.focal.split(" (").next().unwrap_or(""), s.aperture.as_str(), s.shutter.as_str()]
                                    .into_iter()
                                    .filter(|v| !v.is_empty())
                                    .collect();
                                let iso = if s.iso.is_empty() { String::new() } else { format!("ISO {}", s.iso) };
                                let line = big.into_iter().chain((!iso.is_empty()).then_some(iso.as_str())).collect::<Vec<_>>().join("   ");
                                if !line.is_empty() {
                                    ui.label(RichText::new(line).font(st::semibold(font::BODY + 2.0)).color(st::TEXT));
                                    ui.add_space(space::S);
                                }
                                rows(
                                    ui,
                                    "info-shot",
                                    &[
                                        (tr!("Kamera"), s.camera.clone()),
                                        (tr!("Objektiv"), s.lens.clone()),
                                        (tr!("Brennweite"), s.focal.clone()),
                                        (tr!("Blende"), s.aperture.clone()),
                                        (tr!("Verschluss"), s.shutter.clone()),
                                        ("ISO", s.iso.clone()),
                                        (tr!("Korrektur"), s.exposure_comp.clone()),
                                        (tr!("Programm"), s.program.clone()),
                                        (tr!("Messung"), s.metering.clone()),
                                        (tr!("Weißabgleich"), s.white_balance.clone()),
                                        (tr!("Blitz"), s.flash.clone()),
                                        (tr!("Aufgenommen"), taken_text(&s.taken)),
                                        ("GPS", s.gps.clone()),
                                    ],
                                );
                            }
                            None => {
                                ui.label(RichText::new(tr!("Keine Aufnahmedaten (EXIF) gefunden")).color(st::MUTED));
                            }
                        }
                    }
                    Section::Look => {
                        if let Some(look) = look {
                            self.info_look(ui, look);
                        }
                    }
                    Section::Quality => self.info_quality(ui, gi),
                    Section::File => {
                        let mut file_rows: Vec<(&str, String)> = Vec::new();
                        if let Some(info) = self.display_path(gi).and_then(|p| self.infos.get(&p)) {
                            let [w, h] = info.size;
                            let mp = w as f64 * h as f64 / 1e6;
                            file_rows.push((tr!("Abmessungen"), format!("{w} × {h} ({} MP)", i18n::decimal(mp, 1))));
                        }
                        // Je Datei Endung und Größe (der Name steht oben)
                        let files: Vec<(String, String)> = g
                            .members
                            .iter()
                            .map(|m| {
                                let ext = m.path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
                                let size = std::fs::metadata(&m.path).map(|md| fotocore::size_text(md.len())).unwrap_or_else(|_| tr!("fehlt").into());
                                (ext, size)
                            })
                            .collect();
                        let mut all: Vec<(&str, String)> = file_rows;
                        all.extend(files.iter().map(|(e, s)| (e.as_str(), s.clone())));
                        // Einzahl: „Ordner“ ist als Schlüssel schon die Überschrift „Folders“ der Seitenleiste
                        let folder = if i18n::lang() == Lang::En { "Folder" } else { "Ordner" };
                        all.push((folder, g.folder.display().to_string()));
                        rows(ui, "info-file", &all);
                    }
                    Section::Persons => {
                        rows(ui, "info-content", &[(tr!("Personen"), g.persons.join(", ")), (tr!("Kopfdrehung"), yaw.join(", "))]);
                        if !yaw.is_empty() {
                            ui.label(RichText::new(tr!("Kopfdrehung: 0° = Blick zur Kamera, 90° = Profil (grob geschätzt)")).font(st::body(font::SMALL)).color(st::MUTED));
                        }
                    }
                }
            }
            if let Some((section, a)) = action {
                match a {
                    Action::Reset => order.clear(),
                    _ => move_section(&mut order, &visible, section, matches!(a, Action::Up)),
                }
                self.settings.info_order = order.iter().map(|s| s.key().to_string()).collect();
                self.settings.save();
                ui.data_mut(|d| d.insert_temp(moved_id, section.key()));
                ui.ctx().request_repaint();
            }
            ui.add_space(space::M);
            ui.label(RichText::new(tr!("Taste I blendet diese Spalte aus")).font(st::body(font::CAPTION)).color(st::MUTED));
        });
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use Section::*;

    fn keys(v: &[Section]) -> Vec<String> {
        v.iter().map(|s| s.key().to_string()).collect()
    }

    #[test]
    fn saved_order_is_completed() {
        assert_eq!(section_order(&[]), Section::ALL);
        let own = [Look, Persons, Keywords, Shot, Quality, File];
        assert_eq!(section_order(&keys(&own)), own);
        // Unbekanntes und Doppeltes fällt weg, Fehlendes kommt hinter seinen Vorgänger
        let saved: Vec<String> = ["file", "neu", "shot", "file", "keywords"].map(String::from).to_vec();
        assert_eq!(section_order(&saved), [File, Persons, Shot, Look, Quality, Keywords]);
    }

    #[test]
    fn moving_skips_hidden_sections() {
        let mut o = Section::ALL.to_vec();
        move_section(&mut o, &Section::ALL, Look, true);
        assert_eq!(o, [Keywords, Look, Shot, Quality, File, Persons]);
        // Bild ohne Look: Aufnahme springt mit einem Klick über die Stichwörter
        move_section(&mut o, &[Keywords, Shot, Quality, File], Shot, true);
        assert_eq!(o, [Shot, Keywords, Look, Quality, File, Persons]);
        move_section(&mut o, &[Shot, Keywords, Quality, File], File, false);
        move_section(&mut o, &[Shot, Keywords, Quality, File], Shot, true);
        assert_eq!(o, [Shot, Keywords, Look, Quality, File, Persons], "am Rand passiert nichts");
        move_section(&mut o, &[Shot, Keywords, Quality, File], Keywords, false);
        assert_eq!(o, [Shot, Look, Quality, Keywords, File, Persons]);
    }

    #[test]
    fn order_survives_saving() {
        let s = crate::config::Settings { info_order: keys(&[Look, Shot]), ..Default::default() };
        let back: crate::config::Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back.info_order, s.info_order);
    }

    /// Klick auf den Pfeil in der Überschrift; lange Titel verbreitern die Spalte nicht.
    #[test]
    fn heading_arrows_report_clicks_and_keep_width() {
        let ctx = egui::Context::default();
        let mut got = None;
        let mut heading = egui::Rect::NOTHING;
        for step in 0..4 {
            let mut events = Vec::new();
            if step > 0 {
                let side = font::CAPTION + space::S;
                let pos = egui::pos2(heading.right() - side * 1.5, heading.top() + space::M + side / 2.0);
                events.push(egui::Event::PointerMoved(pos));
                if step > 1 {
                    events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: step == 2, modifiers: Default::default() });
                }
            }
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(600.0, 400.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                ui.allocate_ui(Vec2::new(200.0, 300.0), |ui| {
                    let r = ui.vertical(|ui| section_heading(ui, Look, "EINE SEHR LANGE ÜBERSCHRIFT, DIE NICHT IN DIE SPALTE PASST", false, false, false));
                    heading = r.response.rect;
                    got = got.or(r.inner);
                });
            });
            out.textures_delta.clear();
        }
        assert!(heading.width() <= 200.5, "{heading:?}");
        assert!(matches!(got, Some(Action::Up)));
    }
}
