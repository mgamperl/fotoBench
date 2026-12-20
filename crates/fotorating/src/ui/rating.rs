//! Bewerten: Sterne, Pick/Reject und „zu löschen“ für die Auswahl setzen (über den
//! [`crate::writer`] in die XMP-Sidecars) sowie das Kontextmenü eines Fotos.

use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText};
use fotocore::theme::font;
use fotocore::{i18n, tr, trn};
use fotocore::xmp::{Labels, Pick};

use crate::style as st;
use crate::writer;

use super::{App, Mode};

impl App {
    /// Gruppen, auf die eine Bewertung wirkt.
    pub(super) fn targets(&self) -> Vec<usize> {
        if let Some(gi) = self.rate_only {
            return vec![gi];
        }
        match self.mode {
            Mode::Compare => self.cmp_items.get(self.cmp_active).copied().into_iter().collect(),
            Mode::Grid if self.selected.len() > 1 && self.current_idx().is_some_and(|c| self.selected.contains(&c)) => {
                let mut v: Vec<usize> = self.selected.iter().copied().collect();
                v.sort();
                v
            }
            _ => self.current_idx().into_iter().collect(),
        }
    }

    /// Wendet eine Änderung auf die Auswahl an. `stars`: es ist eine Sterne-Bewertung
    /// (Auto-Weiter dann nur, wenn „auch nach Sternen“ eingestellt ist).
    pub(super) fn apply(&mut self, stars: bool, f: impl Fn(&[Labels]) -> Box<dyn Fn(&mut Labels)>) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let before: Vec<Labels> = targets.iter().map(|&i| self.groups[i].labels).collect();
        let change = f(&before);
        let mut states = Vec::new();
        let mut first: Option<(Labels, Labels)> = None;
        for &i in &targets {
            let g = &mut self.groups[i];
            let old = g.labels;
            change(&mut g.labels);
            g.labels = Labels::coupled(old, g.labels);
            if g.labels == old {
                continue;
            }
            first.get_or_insert((old, g.labels));
            let g = &self.groups[i];
            states.extend(self.photo_state(i, old, g.color, &g.keywords));
            let g = &self.groups[i];
            self.writer.send(writer::Request {
                folder: g.folder.clone(),
                stem: g.stem.clone(),
                exts: g.extensions(),
                jpegs: g.members.iter().filter(|m| m.kind == fotocore::library::Kind::Jpeg).map(|m| m.path.clone()).collect(),
                labels: g.labels,
                extra: Default::default(),
                embed_jpeg: self.settings.embed_jpeg,
            });
        }
        if let Some((old, new)) = first {
            let label = fotocore::activity::describe_labels(old, new, states.len());
            self.log_photos(fotocore::activity::Kind::Rating, label, states);
        }
        // Bewerten direkt auf einer Kachel blättert nicht weiter
        let advance = self.rate_only.is_none() && self.settings.auto_advance && (!stars || self.settings.advance_on_stars);
        if advance && targets.len() == 1 {
            if self.mode == Mode::Compare {
                // Im Vergleich wird das nächste verglichene Bild aktiv; am letzten bleibt es stehen
                self.cmp_active = compare_advance(self.cmp_active, self.cmp_items.len());
            } else {
                self.go(1);
            }
        }
    }

    /// Kontextmenü (Rechtsklick) auf einem Foto: Bewertung und Befehle.
    /// Wirkt wie die Tastenkürzel auf die aktuelle Auswahl.
    pub(super) fn photo_menu(&mut self, ui: &mut egui::Ui) {
        let targets = self.targets();
        let Some(&first) = targets.first() else {
            ui.close();
            return;
        };
        ui.set_min_width(230.0);
        let n = targets.len();
        let labels: Vec<Labels> = targets.iter().map(|&i| self.groups[i].labels).collect();
        let all = |f: &dyn Fn(&Labels) -> bool| labels.iter().all(f);
        let title = if n > 1 { trn!(n, "{n} Foto", "{n} Fotos") } else { self.groups[first].stem.clone() };
        ui.label(RichText::new(title).font(st::semibold(font::CAPTION + 0.5)).color(st::MUTED));
        ui.separator();
        let item = |ui: &mut egui::Ui, text: String, key: &str, on: bool| {
            ui.add(egui::Button::new(text).shortcut_text(key).selected(on)).clicked()
        };
        // Sterne als Untermenü: hält das Kontextmenü kurz; daneben die aktuelle Bewertung
        let same = labels.first().map(|l| l.rating).filter(|r| labels.iter().all(|l| l.rating == *r));
        let current = match same {
            Some(0) => tr!("keine").to_string(),
            Some(r) => st::stars(r),
            None => tr!("unterschiedlich").to_string(),
        };
        let mut rate = None;
        ui.menu_button(tr!("Bewertung: {current}", current), |ui| {
            for r in (0..=5u8).rev() {
                let text = if r == 0 { tr!("Keine Sterne").to_string() } else { st::stars(r) };
                if item(ui, text, &r.to_string(), same == Some(r)) {
                    rate = Some(r);
                }
            }
        })
        .response
        .on_hover_text(tr!("Sterne 0–5 (Tasten 0–5)"));
        if let Some(r) = rate {
            self.set_rating(r);
            ui.close();
        }
        if item(ui, tr!("✔ Pick (ausgewählt)").into(), "P", all(&|l| l.pick == Pick::Accepted)) {
            self.toggle_pick(Pick::Accepted);
            ui.close();
        }
        if item(ui, tr!("✖ Reject (abgelehnt)").into(), "X", all(&|l| l.pick == Pick::Rejected)) {
            self.toggle_pick(Pick::Rejected);
            ui.close();
        }
        if item(ui, tr!("Markierung entfernen").into(), "U", false) {
            self.apply(false, |_| Box::new(|l: &mut Labels| l.pick = Pick::None));
            ui.close();
        }
        if item(ui, tr!("🗑 Zum Löschen vormerken").into(), "D", all(&|l| l.to_delete)) {
            self.toggle_delete();
            ui.close();
        }
        ui.separator();
        self.marks_menu(ui, &targets);
        // „Vorgemerkte jetzt löschen“ steht nicht hier, sondern als Knopf in der Kopfleiste
        ui.separator();
        if self.mode == Mode::Compare {
            if item(ui, tr!("Vergleich beenden").into(), "C", false) {
                self.leave_compare();
                ui.close();
            }
        } else if item(ui, if n > 1 { tr!("{n} Fotos vergleichen", n) } else { tr!("Vergleichen").into() }, "C", false) {
            self.enter_compare();
            ui.close();
        }
        if self.mode == Mode::Grid {
            if item(ui, tr!("In der Lupe ansehen").into(), "Enter", false) {
                self.mode = Mode::Loupe;
                ui.close();
            }
        } else if item(ui, tr!("Zur Rasteransicht").into(), "G", false) {
            if self.mode == Mode::Compare {
                self.leave_compare();
            }
            self.mode = Mode::Grid;
            ui.close();
        }
        if let Some((std_label, alt_label)) = self.groups[first].switch_labels() {
            let t = tr!("{what} anzeigen", what = i18n::t(if self.raw_mode { std_label } else { &alt_label }));
            if item(ui, t.into(), "R", false) {
                self.raw_mode = !self.raw_mode;
                ui.close();
            }
        }
        if n == 1 && self.mode == Mode::Loupe {
            self.edit_menu(ui);
        } else if self.mode == Mode::Grid {
            self.batch_edit_menu(ui, &targets);
        }
        ui.separator();
        self.album_menu(ui, &targets);
        let text = if n > 1 { tr!("Bildqualität von {n} Fotos neu berechnen", n) } else { tr!("Bildqualität neu berechnen").into() };
        self.recompute_button(ui, &text, |app| {
            let items = targets.iter().filter_map(|&i| app.groups.get(i)).map(|g| (g.folder.to_string_lossy().to_string(), g.stem.clone())).collect();
            let label = if n > 1 { tr!("{n} ausgewählte Fotos", n) } else { app.groups[first].stem.clone() };
            (fotocore::quality_redo::Scope::Groups(items), label)
        });
        ui.separator();
        let path = self.display_path(first);
        if let Some(p) = &path {
            ui.menu_button(tr!("Öffnen in"), |ui| self.open_in_menu(ui, p, &targets));
            if ui.button(if n > 1 { tr!("Pfade kopieren") } else { tr!("Pfad kopieren") }).clicked() {
                let text = targets.iter().filter_map(|&i| self.display_path(i)).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n");
                ui.ctx().copy_text(text);
                self.set_status(if n > 1 { tr!("{n} Pfade kopiert", n) } else { tr!("Pfad kopiert").into() }, false);
                ui.close();
            }
        }
    }

    /// Untermenü „Öffnen in“: Dateimanager, fotoViewer und die eingerichteten Programme
    /// (Einstellungen → Programme). `p` = angezeigte Datei des ersten Fotos.
    pub(super) fn open_in_menu(&mut self, ui: &mut egui::Ui, p: &Path, targets: &[usize]) {
        ui.set_min_width(220.0);
        if ui.button(fotocore::os::FILE_MANAGER).on_hover_text(tr!("Ordner öffnen und die Datei markieren")).clicked() {
            if let Err(e) = fotocore::os::reveal(p) {
                log::warn!("{e:#}");
            }
            ui.close();
        }
        if let Some(v) = fotocore::os::sibling_exe("fotoviewer").filter(|v| v.is_file())
            && ui.button("fotoViewer").clicked()
        {
            let _ = std::process::Command::new(v).arg(p).spawn();
            ui.close();
        }
        let tools: Vec<fotocore::open_with::Tool> = self.settings.open_tools.clone();
        if !tools.is_empty() {
            ui.separator();
        }
        for t in &tools {
            let ready = t.ready();
            let name = if t.name.trim().is_empty() { t.exe.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default() } else { t.name.clone() };
            let r = ui.add_enabled(ready, egui::Button::new(name));
            let r = if ready {
                r.on_hover_text(if t.wants_folder() { tr!("Übergibt den Ordner des Fotos") } else { tr!("Übergibt die Datei (bei Mehrfachauswahl alle)") })
            } else {
                r.on_disabled_hover_text(tr!("Programmdatei nicht gefunden – Pfad unter Einstellungen → Programme angeben"))
            };
            if r.clicked() {
                self.open_in_tool(t, targets);
                ui.close();
            }
        }
        ui.separator();
        if ui.button(tr!("Programme einrichten …")).on_hover_text(tr!("Weitere Programme hinzufügen: DxO PhotoLab, greycard, LightCraft, eigene …")).clicked() {
            self.open_settings(super::settings_win::Tab::Programs);
            ui.close();
        }
    }

    /// Öffnet die Fotos `targets` im Programm `t` (RAW oder angezeigte Datei, höchstens 50).
    fn open_in_tool(&mut self, t: &fotocore::open_with::Tool, targets: &[usize]) {
        const MAX: usize = 50;
        let mut files: Vec<PathBuf> = Vec::new();
        for &gi in targets {
            let Some(g) = self.groups.get(gi) else { continue };
            if let Some(f) = g.display(t.raw || self.raw_mode) {
                files.push(f.to_path_buf());
            }
        }
        let total = files.len();
        files.truncate(MAX);
        match fotocore::open_with::launch(t, &files) {
            Ok(()) if total > MAX => self.set_status(tr!("{name}: nur die ersten {max} von {total} Fotos geöffnet", name = t.name, max = MAX, total), true),
            Ok(()) => self.set_status(tr!("In {name} geöffnet", name = t.name), false),
            Err(e) => {
                log::warn!("Öffnen in {}: {e:#}", t.name);
                self.set_status(tr!("{name} ließ sich nicht starten: {e}", name = t.name, e = format!("{e:#}")), true);
            }
        }
    }

    /// Führt `f` (Bewerten, Farbe, Markierung) nur für die Aufnahme `gi` aus statt für die Auswahl.
    pub(super) fn rate_one(&mut self, gi: usize, f: impl FnOnce(&mut Self)) {
        let old = self.rate_only.replace(gi);
        f(self);
        self.rate_only = old;
    }

    pub(super) fn set_rating(&mut self, n: u8) {
        self.apply(true, move |_| Box::new(move |l: &mut Labels| l.rating = n));
    }

    pub(super) fn toggle_pick(&mut self, p: Pick) {
        self.apply(false, move |before| {
            let all = before.iter().all(|l| l.pick == p);
            Box::new(move |l: &mut Labels| l.pick = if all { Pick::None } else { p })
        });
    }

    pub(super) fn toggle_delete(&mut self) {
        self.apply(false, |before| {
            let all = before.iter().all(|l| l.to_delete);
            Box::new(move |l: &mut Labels| l.to_delete = !all)
        });
    }
}

/// Auto-Weiter im Vergleich: Index des nächsten aktiven Bildes (bleibt am letzten stehen).
fn compare_advance(active: usize, len: usize) -> usize {
    if active + 1 < len { active + 1 } else { active }
}

#[cfg(test)]
mod compare_tests {
    use super::compare_advance;

    #[test]
    fn advance_stops_at_last() {
        assert_eq!(compare_advance(0, 3), 1);
        assert_eq!(compare_advance(1, 3), 2);
        assert_eq!(compare_advance(2, 3), 2);
        assert_eq!(compare_advance(0, 0), 0);
    }
}
