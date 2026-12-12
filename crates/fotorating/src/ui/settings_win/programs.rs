//! Tab „Programme“ der Einstellungen: Programme für Rechtsklick → „Öffnen in“.
//!
//! Beim Öffnen des Tabs sucht ein Hintergrund-Thread die bekannten Programme
//! (`fotocore::open_with::KNOWN`) auf diesem Rechner; das Menü „+ Programm hinzufügen“ zeigt,
//! welche gefunden wurden. Wird eines hinzugefügt, steht der gefundene Pfad schon drin,
//! sonst gibt der Nutzer ihn an („Durchsuchen …“). Eigene Programme bekommen Pfad und
//! Aufrufvorlage von Hand. Jede Änderung wird sofort gespeichert.

use std::path::PathBuf;
use std::sync::mpsc;

use eframe::egui::{self, RichText};
use fotocore::open_with::{self, KNOWN, Tool};
use fotocore::theme::{font, space};
use fotocore::{i18n, tr};

use crate::style as st;
use crate::ui::App;

#[derive(Default)]
pub(in crate::ui) struct ProgramsUi {
    /// Suchergebnis je bekanntem Programm (Index wie `KNOWN`); `None` = noch nicht gesucht.
    found: Option<Vec<Option<PathBuf>>>,
    scan: Option<mpsc::Receiver<Vec<Option<PathBuf>>>>,
    /// Hinweis je Zeile (z. B. „nicht gefunden“), Index wie `settings.open_tools`.
    notes: Vec<Option<String>>,
}

impl ProgramsUi {
    /// Suche im Hintergrund starten (einmal je Öffnen des Fensters).
    fn ensure_scan(&mut self, ctx: &egui::Context) {
        if self.found.is_some() || self.scan.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = KNOWN.iter().map(open_with::detect).collect();
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.scan = Some(rx);
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.scan
            && let Ok(r) = rx.try_recv()
        {
            self.found = Some(r);
            self.scan = None;
        }
    }

    /// Gefundener Pfad eines bekannten Programms (Suche läuft noch: jetzt gleich suchen).
    fn path_of(&self, idx: usize) -> Option<PathBuf> {
        match &self.found {
            Some(f) => f.get(idx).cloned().flatten(),
            None => open_with::detect(&KNOWN[idx]),
        }
    }

    /// Vergisst das Suchergebnis (nächstes Öffnen sucht neu, z. B. nach einer Installation).
    pub(in crate::ui) fn reset(&mut self) {
        self.found = None;
        self.scan = None;
    }
}

impl App {
    pub(in crate::ui) fn ui_settings_programs(&mut self, ui: &mut egui::Ui) {
        self.settings_win.programs.ensure_scan(ui.ctx());
        self.settings_win.programs.poll();
        let n = self.settings.open_tools.len();
        self.settings_win.programs.notes.resize(n, None);

        ui.add_space(space::M);
        ui.label(RichText::new(tr!("Öffnen in …")).font(st::semibold(font::BODY)).color(st::ACCENT));
        ui.add_space(space::XS);
        ui.label(
            RichText::new(tr!(
                "Programme, in denen du Fotos über Rechtsklick → „Öffnen in“ öffnest. Explorer und fotoViewer stehen dort immer. Bekannte Programme sucht fotoLib selbst; findet es eines nicht, gib den Pfad an."
            ))
            .color(st::MUTED),
        );
        ui.add_space(space::S);

        let mut changed = false;
        let mut remove = None;
        let mut swap = None;
        for i in 0..n {
            egui::Frame::new().fill(st::SURFACE).corner_radius(fotocore::theme::radius::MEDIUM).inner_margin(space::M).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let found_hint = self.settings.open_tools[i].known().map(|k| i18n::t(k.note));
                let t = &mut self.settings.open_tools[i];
                ui.horizontal(|ui| {
                    changed |= ui.add(fotocore::ui_kit::text_field(&mut t.name).desired_width(240.0).hint_text(tr!("Name im Menü"))).changed();
                    let (txt, c) = if t.exe.as_os_str().is_empty() {
                        (tr!("⚠ Pfad fehlt").to_string(), st::WARNING)
                    } else if t.ready() {
                        (tr!("✓ bereit").to_string(), st::PICK)
                    } else {
                        (tr!("⚠ Programmdatei nicht gefunden").to_string(), st::WARNING)
                    };
                    ui.label(RichText::new(txt).color(c));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(tr!("Entfernen")).clicked() {
                            remove = Some(i);
                        }
                        if i + 1 < n && ui.button("↓").on_hover_text(tr!("Im Menü weiter nach unten")).clicked() {
                            swap = Some((i, i + 1));
                        }
                        if i > 0 && ui.button("↑").on_hover_text(tr!("Im Menü weiter nach oben")).clicked() {
                            swap = Some((i - 1, i));
                        }
                    });
                });
                ui.add_space(space::XS);
                egui::Grid::new(("open-tool", i)).num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
                    ui.label(RichText::new(tr!("Programm:")).color(st::MUTED));
                    ui.horizontal(|ui| {
                        let mut s = t.exe.display().to_string();
                        if ui.add(fotocore::ui_kit::text_field(&mut s).desired_width(520.0).hint_text(tr!("Pfad zur .exe"))).changed() {
                            t.exe = PathBuf::from(s.trim().trim_matches('"'));
                            changed = true;
                        }
                        if ui.button(tr!("Durchsuchen …")).clicked() {
                            let mut d = rfd::FileDialog::new().set_title(tr!("Programm wählen"));
                            if cfg!(windows) {
                                d = d.add_filter(tr!("Programme"), &["exe"]);
                            }
                            if let Some(dir) = t.exe.parent().filter(|d| d.is_dir()) {
                                d = d.set_directory(dir);
                            }
                            if let Some(f) = d.pick_file() {
                                t.exe = f;
                                changed = true;
                            }
                        }
                        if let Some(idx) = KNOWN.iter().position(|k| k.id == t.id)
                            && ui.button(tr!("Suchen")).on_hover_text(tr!("Installationsort erneut suchen (Registry und Programmordner)")).clicked()
                        {
                            match open_with::detect(&KNOWN[idx]) {
                                Some(p) => {
                                    t.exe = p;
                                    changed = true;
                                    self.settings_win.programs.notes[i] = None;
                                }
                                None => self.settings_win.programs.notes[i] = Some(tr!("{name} wurde auf diesem PC nicht gefunden – bitte den Pfad angeben.", name = t.name)),
                            }
                        }
                    });
                    ui.end_row();
                    ui.label(RichText::new(tr!("Aufruf:")).color(st::MUTED));
                    ui.horizontal(|ui| {
                        changed |= ui
                            .add(fotocore::ui_kit::text_field(&mut t.args).desired_width(300.0))
                            .on_hover_text(tr!(
                                "Argumente für das Programm. {file} = die Dateien (je ein Argument, bei Mehrfachauswahl alle), {folder} = ihr Ordner. Ohne Platzhalter werden die Dateien angehängt."
                            ))
                            .changed();
                        changed |= ui
                            .checkbox(&mut t.raw, tr!("RAW-Datei bevorzugen"))
                            .on_hover_text(tr!("An: die RAW-Datei der Aufnahme übergeben, wenn es eine gibt. Aus: die gerade angezeigte Datei (JPG oder RAW, Taste R)."))
                            .changed();
                    });
                    ui.end_row();
                });
                if let Some(note) = &self.settings_win.programs.notes[i] {
                    ui.label(RichText::new(note).color(st::WARNING));
                }
                if let Some(h) = found_hint {
                    ui.label(RichText::new(h).font(egui::FontId::proportional(font::SMALL)).color(st::MUTED));
                }
            });
            ui.add_space(space::S);
        }
        if let Some((a, b)) = swap {
            self.settings.open_tools.swap(a, b);
            self.settings_win.programs.notes.swap(a, b);
            changed = true;
        }
        if let Some(i) = remove {
            self.settings.open_tools.remove(i);
            self.settings_win.programs.notes.remove(i);
            changed = true;
        }

        let mut add: Option<(Tool, Option<String>)> = None;
        ui.menu_button(tr!("+ Programm hinzufügen"), |ui| {
            ui.set_min_width(300.0);
            let p = &self.settings_win.programs;
            for (idx, k) in KNOWN.iter().enumerate() {
                if self.settings.open_tools.iter().any(|t| t.id == k.id) {
                    continue;
                }
                let state = match &p.found {
                    None => tr!("wird gesucht …").to_string(),
                    Some(f) if f.get(idx).is_some_and(Option::is_some) => tr!("gefunden").to_string(),
                    Some(_) => tr!("nicht gefunden").to_string(),
                };
                let found = p.found.as_ref().is_some_and(|f| f.get(idx).is_some_and(Option::is_some));
                let text = RichText::new(format!("{}  ·  {state}", k.name)).color(if found { st::TEXT } else { st::MUTED });
                if ui.button(text).on_hover_text(i18n::t(k.note)).clicked() {
                    let mut t = Tool::from_known(k);
                    let note = match p.path_of(idx) {
                        Some(path) => {
                            t.exe = path;
                            None
                        }
                        None => Some(tr!("{name} wurde auf diesem PC nicht gefunden – bitte den Pfad angeben.", name = k.name)),
                    };
                    add = Some((t, note));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(tr!("Eigenes Programm …")).on_hover_text(tr!("Beliebiges Programm mit eigenem Pfad und Aufruf")).clicked() {
                add = Some((Tool { name: tr!("Eigenes Programm").into(), ..Tool::default() }, None));
                ui.close();
            }
        });
        if let Some((t, note)) = add {
            self.settings.open_tools.push(t);
            self.settings_win.programs.notes.push(note);
            changed = true;
        }
        if changed {
            self.settings.save();
        }
    }
}
