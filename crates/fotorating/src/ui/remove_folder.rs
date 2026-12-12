//! Ordner aus der Library entfernen (Kontextmenü im Ordnerbaum und bei den Library-Ordnern).
//!
//! Entfernt werden nur die Einträge der Library – Dateien und Sidecars auf der Platte
//! bleiben unangetastet, siehe [`fotocore::library::Library::remove_folder`].

use std::path::{Path, PathBuf};

use eframe::egui::{self, Key, RichText};
use fotocore::library::path_under;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use crate::db::Source;
use crate::style as st;

pub(super) struct RemoveDialog {
    folder: PathBuf,
    /// Aufnahmen in der Library (samt Unterordnern)
    groups: i64,
    /// Ist der Ordner ein Library-Ordner (oder enthält einen)?
    root: bool,
    error: Option<String>,
}

impl App {
    /// Bestätigungsdialog für „Aus Library entfernen“ öffnen.
    pub(super) fn ask_remove_folder(&mut self, folder: &Path) {
        let groups = self.folders.iter().filter(|f| path_under(&f.path, folder)).map(|f| f.groups).sum();
        let root = self.roots.iter().any(|r| path_under(r, folder));
        self.remove_dialog = Some(RemoveDialog { folder: folder.to_path_buf(), groups, root, error: None });
    }

    pub(super) fn ui_remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.remove_dialog else { return };
        let mut action = 0; // 1 = entfernen, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "remove-folder-dialog", 480.0, false, |ui| {
            ui.label(RichText::new(tr!("Aus Library entfernen?")).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(d.folder.display().to_string()).color(st::MUTED));
            ui.add_space(space::M);
            let what = trn!(d.groups, "{n} Aufnahme", "{n} Aufnahmen");
            ui.label(tr!(
                "{what} aus diesem Ordner und allen Unterordnern verschwinden aus fotoLib – samt Bewertungen in der Library, Stichwörtern, Gesichtern und Albumeinträgen.",
                what
            ));
            ui.add_space(space::XS);
            ui.label(RichText::new(tr!("Die Dateien und Sidecars auf der Platte bleiben unverändert.")).strong());
            ui.add_space(space::XS);
            ui.label(
                RichText::new(if d.root {
                    tr!("Der Library-Ordner wird künftig nicht mehr eingelesen.")
                } else {
                    tr!("Der Ordner wird beim Einlesen des Library-Ordners künftig übersprungen.")
                })
                .color(st::MUTED),
            );
            if let Some(e) = &d.error {
                ui.add_space(space::XS);
                ui.label(RichText::new(e).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("Entfernen")).strong().color(st::REJECT)).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.apply_remove_folder(),
            2 => self.remove_dialog = None,
            _ => {}
        }
    }

    fn apply_remove_folder(&mut self) {
        let Some(d) = self.remove_dialog.take() else { return };
        // Noch wartende Scans in diesem Ordner verwerfen
        self.scans.retain(|s| s.started || !path_under(&s.root, &d.folder));
        match self.lib.remove_folder(&d.folder) {
            Ok(n) => {
                log::info!("Aus Library entfernt: {} ({n} Dateien)", d.folder.display());
                let name = d.folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| d.folder.display().to_string());
                self.reload_sources();
                self.reload_albums();
                self.faces.reload_all();
                self.face_cache.clear();
                self.settings.favorite_folders.retain(|f| !path_under(Path::new(f), &d.folder));
                self.settings.save();
                if matches!(&self.source, Some(Source::Folder(p)) if path_under(p, &d.folder)) {
                    self.source = None;
                    self.groups.clear();
                    self.view.clear();
                    self.selected.clear();
                    self.title.clear();
                    self.open(Source::All);
                } else {
                    self.reload_groups(None);
                }
                self.set_status(tr!("„{name}“ aus der Library entfernt (Dateien unverändert)", name), false);
            }
            Err(e) => self.remove_dialog = Some(RemoveDialog { error: Some(format!("{e:#}")), ..d }),
        }
    }
}
