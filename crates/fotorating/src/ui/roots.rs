//! Library-Ordner bearbeiten (Seitenleiste „Library-Ordner“): neu einlesen, Ordner ändern,
//! entfernen. Überlappende Library-Ordner (einer liegt in einem anderen) werden markiert und
//! lassen sich entfernen, ohne dass Fotos aus der Library verschwinden – der umfassende
//! Library-Ordner deckt sie weiter ab.

use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText, Sense};
use fotocore::library::{path_under, Library};
use fotocore::theme::space;
use fotocore::{tr, trn};

use super::App;
use crate::style as st;

impl App {
    /// Library-Ordner, in dem `root` liegt (falls es einen anderen gibt).
    fn outer_root(&self, root: &Path) -> Option<PathBuf> {
        self.roots.iter().filter(|o| o.as_path() != root && path_under(root, o)).min_by_key(|o| o.as_os_str().len()).cloned()
    }

    /// Nur den Eintrag als Library-Ordner entfernen (für Ordner, die ein anderer
    /// Library-Ordner abdeckt): Fotos, Bewertungen usw. bleiben in der Library.
    fn remove_nested_roots(&mut self, roots: &[PathBuf]) {
        let res = Library::open_default().and_then(|lib| {
            for r in roots {
                lib.conn.execute("DELETE FROM roots WHERE lower(rtrim(path, '\\')) = lower(rtrim(?1, '\\'))", [r.to_string_lossy()])?;
            }
            Ok(())
        });
        match res {
            Ok(()) => {
                log::info!("Überlappende Library-Ordner entfernt: {roots:?}");
                self.reload_sources();
                self.set_status(
                    trn!(
                        roots.len(),
                        "{n} überlappender Library-Ordner entfernt – die Fotos bleiben in der Library",
                        "{n} überlappende Library-Ordner entfernt – die Fotos bleiben in der Library"
                    ),
                    false,
                );
            }
            Err(e) => self.set_status(tr!("Library-Ordner entfernen: {e}", e = format!("{e:#}")), true),
        }
    }

    /// Library-Ordner durch einen anderen ersetzen.
    fn change_root(&mut self, old: &Path) {
        let Some(new) = rfd::FileDialog::new().set_title(tr!("Library-Ordner ändern")).set_directory(old).pick_folder() else { return };
        if new == old {
            return;
        }
        // neuer Ordner kommt in die Library (wird eingelesen)
        self.start_scan(new.clone());
        if path_under(old, &new) {
            // alter liegt im neuen: nur den Eintrag entfernen, Fotos bleiben
            self.remove_nested_roots(&[old.to_path_buf()]);
        } else {
            // sonst: alten Ordner wie gewohnt (mit Rückfrage) aus der Library nehmen
            self.ask_remove_folder(old);
        }
    }

    /// Abschnitt „Library-Ordner“ in der Seitenleiste.
    pub(super) fn ui_library_roots(&mut self, ui: &mut egui::Ui) {
        let roots = self.roots.clone();
        let nested: Vec<(PathBuf, PathBuf)> = roots.iter().filter_map(|r| self.outer_root(r).map(|o| (r.clone(), o))).collect();
        for r in &roots {
            let outer = nested.iter().find(|(n, _)| n == r).map(|(_, o)| o.clone());
            ui.horizontal(|ui| {
                if ui.small_button("↻").on_hover_text(tr!("Neu einlesen")).clicked() {
                    self.start_scan(r.clone());
                }
                let remove = ui.small_button("×").on_hover_text(if outer.is_some() {
                    tr!("Als Library-Ordner entfernen – liegt in einem anderen Library-Ordner, die Fotos bleiben")
                } else {
                    tr!("Aus Library entfernen … (mit Rückfrage, Dateien bleiben)")
                });
                if remove.clicked() {
                    if outer.is_some() {
                        self.remove_nested_roots(std::slice::from_ref(r));
                    } else {
                        self.ask_remove_folder(r);
                    }
                }
                let mut text = RichText::new(r.display().to_string()).color(st::MUTED);
                if outer.is_some() {
                    text = RichText::new(format!("⚠ {}", r.display())).color(st::WARNING);
                }
                let mut tip = r.display().to_string();
                if let Some(o) = &outer {
                    tip.push_str("\n\n");
                    tip.push_str(&tr!("Überlappt: liegt in Library-Ordner {dir}.\nKann entfernt werden – die Fotos bleiben in der Library.", dir = o.display()));
                }
                let resp = ui.add(egui::Label::new(text).truncate().sense(Sense::click())).on_hover_text(tip);
                resp.context_menu(|ui| {
                    if ui.button(tr!("Neu einlesen")).clicked() {
                        self.start_scan(r.clone());
                        ui.close();
                    }
                    if ui.button(tr!("Ordner ändern …")).on_hover_text(tr!("Anderen Ordner wählen; der neue wird eingelesen")).clicked() {
                        ui.close();
                        self.change_root(r);
                    }
                    if outer.is_some() && ui.button(tr!("Als Library-Ordner entfernen (Fotos bleiben)")).clicked() {
                        self.remove_nested_roots(std::slice::from_ref(r));
                        ui.close();
                    }
                    if ui.button(tr!("Aus Library entfernen …")).on_hover_text(tr!("Fotos dieses Ordners aus der Library nehmen – die Dateien auf der Platte bleiben unverändert")).clicked() {
                        self.ask_remove_folder(r);
                        ui.close();
                    }
                });
            });
        }
        if !nested.is_empty() {
            ui.add_space(space::XS);
            let n = nested.len();
            let label = trn!(n, "{n} überlappenden Ordner entfernen", "{n} überlappende Ordner entfernen");
            if ui
                .button(RichText::new(label).color(st::WARNING))
                .on_hover_text(tr!("Library-Ordner, die in einem anderen Library-Ordner liegen, als eigenen Eintrag entfernen – die Fotos bleiben in der Library"))
                .clicked()
            {
                let list: Vec<PathBuf> = nested.into_iter().map(|(n, _)| n).collect();
                self.remove_nested_roots(&list);
            }
        }
    }
}
