//! Info-Spalte (Taste I): Aufnahmedaten des aktuellen Bilds – Kamera, Objektiv,
//! Brennweite, Blende, Verschlusszeit, ISO … –, Bildqualität (`quality_ui`) sowie Dateien,
//! Abmessungen und Personen;
//! Farbe, NSFW und Stichwörter lassen sich hier auch setzen (für die ganze Auswahl).
//!
//! Die Abschnitte lassen sich mit den Pfeilen in ihrer Überschrift (oder per Rechtsklick darauf)
//! verschieben; die Reihenfolge steht in den Einstellungen (`info_order`). Ein Klick auf die
//! Überschrift klappt den Abschnitt zu (`info_collapsed`). Welche Angaben er zeigt, wählt man
//! im Rechtsklick-Menü der Überschrift, ganze Abschnitte unter „Anzeige anpassen“ (`info_hidden`).

use eframe::egui::{self, RichText, Sense, Vec2};
use fotocore::theme::{font, space};
use fotocore::i18n::{self, Lang};
use fotocore::tr;

use super::sidebar::draw_chevron;
use super::App;
use crate::style as st;

/// Verschiebbarer Abschnitt der Info-Spalte (Name und Markierungen bleiben immer oben).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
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

    fn title(self) -> &'static str {
        match self {
            Section::Keywords => tr!("STICHWÖRTER"),
            Section::Shot => tr!("AUFNAHME"),
            Section::Look => tr!("FUJI-LOOK"),
            Section::Quality => tr!("QUALITÄT"),
            Section::File => tr!("DATEI"),
            Section::Persons => tr!("PERSONEN"),
        }
    }

    /// Einzeln abwählbare Angaben als (Schlüssel, Bezeichnung). Die Bezeichnung ist dieselbe wie
    /// in der Zeile, darüber findet [`Section::detail`] den Schlüssel.
    #[rustfmt::skip]
    fn details(self) -> Vec<(&'static str, &'static str)> {
        match self {
            Section::Keywords => Vec::new(),
            Section::Shot => vec![("shot.main", tr!("Hauptwerte groß")), ("shot.camera", tr!("Kamera")), ("shot.lens", tr!("Objektiv")), ("shot.focal", tr!("Brennweite")), ("shot.aperture", tr!("Blende")), ("shot.shutter", tr!("Verschluss")), ("shot.iso", "ISO"), ("shot.comp", tr!("Korrektur")), ("shot.program", tr!("Programm")), ("shot.metering", tr!("Messung")), ("shot.wb", tr!("Weißabgleich")), ("shot.flash", tr!("Blitz")), ("shot.taken", tr!("Aufgenommen")), ("shot.gps", "GPS")],
            Section::Look => vec![("look.diff", tr!("Abweichungen")), ("look.buttons", tr!("Schaltflächen")), ("look.film", tr!("Filmsimulation")), ("look.drp", tr!("Priorität Dynamikbereich")), ("look.dr", tr!("Dynamikbereich")), ("look.grain", tr!("Körnung")), ("look.chrome", tr!("Farbe Chrom")), ("look.fxblue", tr!("Farbe Chrom FX Blau")), ("look.skin", tr!("Haut glätten")), ("look.wb", tr!("Weißabgleich")), ("look.wbshift", tr!("WB-Verschiebung")), ("look.highlight", tr!("Lichter")), ("look.shadow", tr!("Schatten (Tonwert)")), ("look.mono", tr!("Monochrome Farbe")), ("look.color", tr!("Farbe (Sättigung)")), ("look.sharpness", tr!("Schärfe")), ("look.noise", tr!("Rauschreduzierung")), ("look.clarity", tr!("Klarheit"))],
            Section::Quality => vec![("quality.score", tr!("Gesamtwert")), ("quality.sharp", tr!("Schärfe")), ("quality.face", tr!("am Gesicht")), ("quality.focus", tr!("am Fokuspunkt")), ("quality.best", tr!("schärfster Bereich")), ("quality.high", tr!("Ausgefressen")), ("quality.low", tr!("Abgesoffen")), ("quality.brightness", tr!("Helligkeit")), ("quality.noise", tr!("Rauschen")), ("quality.shake", tr!("Verwacklung")), ("quality.ki", tr!("KI-Wert")), ("quality.scene", tr!("Szene")), ("quality.series", tr!("Serie"))],
            Section::File => vec![("file.size", tr!("Abmessungen")), ("file.files", tr!("Dateien")), ("file.folder", folder_label())],
            Section::Persons => vec![("persons.names", tr!("Personen")), ("persons.yaw", tr!("Kopfdrehung"))],
        }
    }

    /// Schlüssel der Zeile mit dieser Bezeichnung.
    fn detail(self, label: &str) -> Option<&'static str> {
        let found = self.details().into_iter().find(|d| d.1 == label).map(|d| d.0);
        // Die Zeilen je Datei heißen nach ihrer Endung
        found.or((self == Section::File).then_some("file.files"))
    }
}

/// Einzahl: „Ordner“ ist als Schlüssel schon die Überschrift „Folders“ der Seitenleiste
fn folder_label() -> &'static str {
    if i18n::lang() == Lang::En { "Folder" } else { "Ordner" }
}

/// Soll die Angabe oder der Abschnitt mit diesem Schlüssel zu sehen sein?
pub(super) fn shown(hidden: &[String], key: &str) -> bool {
    !hidden.iter().any(|h| h == key)
}

/// Soll die Zeile mit dieser Bezeichnung zu sehen sein?
pub(super) fn row_shown(hidden: &[String], section: Section, label: &str) -> bool {
    section.detail(label).is_none_or(|k| shown(hidden, k))
}

/// Merker: per Rechtsklick auf eine Zeile abgewählte Angabe, [`App::ui_info`] übernimmt sie.
fn picked_id() -> egui::Id {
    egui::Id::unique("info-detail-off")
}

/// Bezeichnung einer Zeile; der Rechtsklick darauf wählt die Angabe ab.
pub(super) fn row_label(ui: &mut egui::Ui, section: Section, label: &str) -> egui::Response {
    let r = ui.add(egui::Label::new(RichText::new(label).color(st::MUTED)).sense(Sense::click()));
    if let Some(key) = section.detail(label) {
        r.context_menu(|ui| {
            if ui.button(tr!("„{label}“ nicht mehr zeigen", label)).on_hover_text(tr!("Wieder einschalten: Rechtsklick auf die Überschrift des Abschnitts")).clicked() {
                ui.data_mut(|d| d.insert_temp(picked_id(), key));
                ui.close();
            }
        });
    }
    r
}

fn toggle(list: &mut Vec<String>, key: &str) {
    if shown(list, key) {
        list.push(key.to_string());
    } else {
        list.retain(|k| k != key);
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
    Collapse,
    /// Angabe oder Abschnitt zeigen bzw. nicht zeigen
    Show(&'static str),
    ShowAll,
}

/// Überschrift eines Abschnitts: Klick klappt auf und zu, Pfeile verschieben. Belegt genau die vorhandene
/// Breite (langer Text wird abgeschnitten), sonst zöge sie die Info-Spalte auf.
fn section_heading(ui: &mut egui::Ui, s: Section, text: &str, first: bool, last: bool, follow: bool, open: bool, hidden: &[String]) -> Option<Action> {
    let mut action = None;
    ui.add_space(space::M);
    let side = font::CAPTION + space::S;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), side), Sense::click());
    if follow {
        // Gerade verschoben: im Blick behalten
        ui.scroll_to_rect(rect, None);
    }
    let arrows = egui::Rect::from_min_max(egui::pos2(rect.right() - 2.0 * side, rect.top()), rect.max);
    let color = if resp.hovered() { st::TEXT } else { st::MUTED };
    let galley = ui.painter().layout_no_wrap(text.to_string(), st::semibold(font::CAPTION + 0.5), color);
    let clip = rect.with_max_x(arrows.left()).intersect(ui.clip_rect());
    ui.painter().with_clip_rect(clip).galley(egui::pos2(rect.left() + side, rect.center().y - galley.size().y / 2.0), galley, color);
    draw_chevron(ui.painter(), egui::pos2(rect.left() + side * 0.4, rect.center().y), open, color);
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
    let tip = if s.details().is_empty() { tr!("Klick klappt den Abschnitt auf oder zu") } else { tr!("Klick klappt den Abschnitt auf oder zu, Rechtsklick wählt die Angaben") };
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
    if resp.clicked() {
        action = Some(Action::Collapse);
    }
    // Bleibt beim Ankreuzen offen, damit sich mehrere Angaben in einem Zug wählen lassen
    egui::Popup::context_menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        for (off, label, a) in [(first, tr!("Nach oben"), Action::Up), (last, tr!("Nach unten"), Action::Down), (false, tr!("Abschnitt nicht mehr zeigen"), Action::Show(s.key()))] {
            if ui.add_enabled(!off, egui::Button::new(label)).clicked() {
                action = Some(a);
                ui.close();
            }
        }
        let details = s.details();
        if !details.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for (key, label) in details {
                    if ui.checkbox(&mut shown(hidden, key), label).changed() {
                        action = Some(Action::Show(key));
                    }
                }
            });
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

            let hidden = self.settings.info_hidden.clone();
            let rows = |ui: &mut egui::Ui, section: Section, id: &str, rows: &[(&str, String)]| {
                egui::Grid::new(id).num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
                    for (k, v) in rows.iter().filter(|(k, v)| !v.is_empty() && row_shown(&hidden, section, k)) {
                        row_label(ui, section, k);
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
                .filter(|s| shown(&hidden, s.key()))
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
                    _ => section.title().to_string(),
                };
                let open = shown(&self.settings.info_collapsed, section.key());
                if let Some(a) = section_heading(ui, section, &title, i == 0, i + 1 == visible.len(), moved == Some(section.key()), open, &hidden) {
                    action = Some((section.key(), a));
                }
                if !open {
                    continue;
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
                                if !line.is_empty() && shown(&hidden, "shot.main") {
                                    ui.label(RichText::new(line).font(st::semibold(font::BODY + 2.0)).color(st::TEXT));
                                    ui.add_space(space::S);
                                }
                                rows(
                                    ui,
                                    section,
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
                        all.push((folder_label(), g.folder.display().to_string()));
                        rows(ui, section, "info-file", &all);
                    }
                    Section::Persons => {
                        rows(ui, section, "info-content", &[(tr!("Personen"), g.persons.join(", ")), (tr!("Kopfdrehung"), yaw.join(", "))]);
                        if !yaw.is_empty() && shown(&hidden, "persons.yaw") {
                            ui.label(RichText::new(tr!("Kopfdrehung: 0° = Blick zur Kamera, 90° = Profil (grob geschätzt)")).font(st::body(font::SMALL)).color(st::MUTED));
                        }
                    }
                }
            }
            if let Some(key) = ui.data_mut(|d| d.remove_temp::<&'static str>(picked_id())) {
                action = Some((key, Action::Show(key)));
            }
            ui.add_space(space::M);
            // Immer erreichbar, auch wenn alle Abschnitte abgewählt sind
            let button = ui.small_button(tr!("Anzeige anpassen …")).on_hover_text(tr!("Abschnitte dieser Spalte wählen. Einzelne Angaben: Rechtsklick auf die Überschrift eines Abschnitts."));
            egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                for s in section_order(&self.settings.info_order) {
                    if ui.checkbox(&mut shown(&hidden, s.key()), s.title()).changed() {
                        action = Some((s.key(), Action::Show(s.key())));
                    }
                }
                ui.separator();
                for (off, label, a) in [(hidden.is_empty(), tr!("Alles anzeigen"), Action::ShowAll), (self.settings.info_order.is_empty(), tr!("Standard-Reihenfolge"), Action::Reset)] {
                    if ui.add_enabled(!off, egui::Button::new(label)).clicked() {
                        action = Some(("", a));
                        ui.close();
                    }
                }
            });
            if let Some((key, a)) = action {
                match a {
                    Action::Up | Action::Down => {
                        if let Some(section) = Section::ALL.into_iter().find(|s| s.key() == key) {
                            move_section(&mut order, &visible, section, matches!(a, Action::Up));
                            self.settings.info_order = order.iter().map(|s| s.key().to_string()).collect();
                            ui.data_mut(|d| d.insert_temp(moved_id, section.key()));
                        }
                    }
                    Action::Reset => self.settings.info_order.clear(),
                    Action::Collapse => toggle(&mut self.settings.info_collapsed, key),
                    Action::Show(k) => toggle(&mut self.settings.info_hidden, k),
                    Action::ShowAll => self.settings.info_hidden.clear(),
                }
                self.settings.save();
                ui.ctx().request_repaint();
            }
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

    /// Jede Look-Zeile ist abwählbar, und die Schlüssel sind eindeutig.
    #[test]
    fn details_cover_rows() {
        use fotocore::fuji_look::Recipe;
        let recipes = [
            Recipe { smooth_skin: 1, ..Recipe::default() },
            Recipe { film: 0x0E, ..Recipe::default() },
            Recipe { dr_priority: 2, ..Recipe::default() },
        ];
        for (label, _) in recipes.iter().flat_map(|r| r.rows()) {
            assert!(Look.detail(label).is_some(), "{label}");
        }
        let mut all: Vec<&str> = Section::ALL.iter().flat_map(|s| s.details()).map(|d| d.0).chain(Section::ALL.map(|s| s.key())).collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
        assert_eq!(File.detail("RAF"), Some("file.files"));
    }

    #[test]
    fn toggled_details_are_remembered() {
        let mut s = crate::config::Settings::default();
        toggle(&mut s.info_hidden, "look.wb");
        toggle(&mut s.info_collapsed, "file");
        let back: crate::config::Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        let wb = tr!("Weißabgleich");
        assert!(!row_shown(&back.info_hidden, Look, wb));
        assert!(row_shown(&back.info_hidden, Shot, wb), "nur im gewählten Abschnitt");
        assert!(!shown(&back.info_collapsed, "file"));
        toggle(&mut s.info_hidden, "look.wb");
        assert!(s.info_hidden.is_empty());
    }

    /// Klick auf den Text der Überschrift klappt zu, die Pfeile daneben nicht.
    #[test]
    fn heading_click_collapses() {
        let ctx = egui::Context::default();
        let mut got = None;
        for step in 0..4 {
            let pos = egui::pos2(40.0, space::M + (font::CAPTION + space::S) / 2.0);
            let mut events = vec![egui::Event::PointerMoved(pos)];
            if step > 1 {
                events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: step == 2, modifiers: Default::default() });
            }
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(300.0, 400.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| got = got.or(section_heading(ui, Shot, "AUFNAHME", false, false, false, true, &[])));
            out.textures_delta.clear();
        }
        assert!(matches!(got, Some(Action::Collapse)));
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
                    let r = ui.vertical(|ui| section_heading(ui, Look, "EINE SEHR LANGE ÜBERSCHRIFT, DIE NICHT IN DIE SPALTE PASST", false, false, false, true, &[]));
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
