//! Unterordner im Ordnerbaum anlegen und löschen (Kontextmenü eines Ordners).
//!
//! * Anlegen: neuer leerer Ordner auf der Platte. Weil die Library nur Ordner mit Fotos kennt,
//!   merkt sich fotoLib angelegte Ordner (`created_folders` in den Einstellungen) und zeigt
//!   sie im Baum, bis Fotos darin liegen – z. B. um Fotos per Ziehen hineinzulegen.
//! * Löschen: der Ordner samt Inhalt wandert in den Papierkorb (immer mit Rückfrage und
//!   Zusammenfassung; auf Laufwerken ohne Papierkorb gar nicht), danach verschwinden seine
//!   Einträge aus der Library. Library-Ordner selbst lassen sich so nicht löschen.
//! * Verschieben: einen Ordner im Baum auf einen anderen ziehen; nach Rückfrage wandert er
//!   samt Inhalt dorthin ([`crate::event::move_folder`], nur auf demselben Laufwerk).
//!   Bewertungen, Library-Einträge und Vorschauen ziehen mit, belegte Namen werden nie
//!   überschrieben.

use std::path::{Path, PathBuf};

use eframe::egui::{self, CursorIcon, FontId, Key, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};
use fotocore::library::path_under;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use crate::db::{FolderInfo, Source};
use crate::folder_tree;
use crate::style as st;

/// Ziehen eines Ordners im Ordnerbaum.
pub(super) struct FolderDrag {
    path: PathBuf,
    start: Pos2,
    /// erst nach ein paar Pixeln Bewegung aktiv (sonst ein normaler Klick)
    active: bool,
}

pub(super) enum FolderDialog {
    New { parent: PathBuf, name: String, focus: bool, error: Option<String> },
    Move { src: PathBuf, dest: PathBuf, shots: i64, error: Option<String> },
    Delete { folder: PathBuf, files: usize, dirs: usize, shots: i64, more: bool, trash: bool, error: Option<String> },
}

/// Höchstens so viele Einträge zählt die Rückfrage beim Löschen (danach „mehr als …“).
const COUNT_LIMIT: usize = 100_000;

/// Zählt Dateien und Unterordner (bis [`COUNT_LIMIT`]); `true` = Grenze erreicht.
fn count_entries(dir: &Path) -> (usize, usize, bool) {
    let (mut files, mut dirs) = (0, 0);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if files + dirs >= COUNT_LIMIT {
                return (files, dirs, true);
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => {
                    dirs += 1;
                    stack.push(e.path());
                }
                Ok(_) => files += 1,
                Err(_) => {}
            }
        }
    }
    (files, dirs, false)
}

/// Prüft einen neuen Ordnernamen (Windows-Regeln, gelten auch anderswo als sicher).
pub(super) fn check_name(name: &str) -> Result<&str, &'static str> {
    let n = name.trim();
    if n.is_empty() {
        return Err(tr!("Bitte einen Namen eingeben."));
    }
    if n.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()) {
        return Err(tr!("Diese Zeichen sind nicht erlaubt: < > : \" / \\ | ? *"));
    }
    if n == "." || n == ".." || n.ends_with('.') {
        return Err(tr!("Der Name darf nicht mit einem Punkt enden."));
    }
    let base = n.split('.').next().unwrap_or(n).to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str())
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(tr!("Dieser Name ist unter Windows reserviert."));
    }
    Ok(n)
}

impl App {
    /// Liegt `path` in einem Library-Ordner (dann darf fotoLib dort Ordner anlegen)?
    pub(super) fn in_library(&self, path: &Path) -> bool {
        self.roots.iter().any(|r| path_under(path, r))
    }

    /// Ist `path` selbst ein Library-Ordner (der lässt sich hier nicht löschen)?
    pub(super) fn is_root(&self, path: &Path) -> bool {
        self.roots.iter().any(|r| r.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
    }

    /// Angelegte, noch leere Ordner in die Ordnerliste aufnehmen (siehe Modul-Doku); was es
    /// nicht mehr gibt oder inzwischen Fotos hat, fällt aus der Merkliste.
    pub(super) fn add_created_folders(&mut self, folders: &mut Vec<FolderInfo>, roots: &[PathBuf]) {
        let before = self.settings.created_folders.len();
        self.settings.created_folders.retain(|c| {
            let p = Path::new(c);
            p.is_dir() && roots.iter().any(|r| path_under(p, r)) && !folders.iter().any(|f| path_under(&f.path, p))
        });
        if self.settings.created_folders.len() != before {
            self.settings.save();
        }
        for c in &self.settings.created_folders {
            let p = PathBuf::from(c);
            if !self.hidden.folder_hidden(&p) {
                folders.push(FolderInfo { path: p, groups: 0 });
            }
        }
    }

    pub(super) fn folder_drag_active(&self) -> bool {
        self.folder_drag.as_ref().is_some_and(|d| d.active)
    }

    /// Zeile im Ordnerbaum als Startpunkt zum Ziehen (Library-Ordner selbst nicht).
    pub(super) fn folder_drag_source(&mut self, ui: &egui::Ui, row: &egui::Response, path: &Path) {
        if self.folder_drag.is_some() || self.photo_drag.is_some() || !row.is_pointer_button_down_on() || self.is_root(path) || !self.in_library(path) {
            return;
        }
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            self.folder_drag = Some(FolderDrag { path: path.to_path_buf(), start: p, active: false });
        }
    }

    /// Ziel ist erlaubt? (`Err` = Grund für den Mitläufer)
    fn move_target_ok(&self, src: &Path, dest: &Path) -> Result<(), &'static str> {
        if path_under(dest, src) {
            return Err(tr!("nicht in sich selbst"));
        }
        if src.parent().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(dest.as_os_str())) {
            return Err(tr!("liegt schon dort"));
        }
        if !self.in_library(dest) {
            return Err(tr!("nur in Library-Ordner"));
        }
        Ok(())
    }

    /// Jeden Frame: Ordner-Ziehen weiterführen bzw. beim Loslassen ablegen (vor dem
    /// Fotos-Ziehen, beide nutzen `drop_folder`).
    pub(super) fn update_folder_drag(&mut self, ctx: &egui::Context) {
        let Some(d) = &self.folder_drag else { return };
        let target = self.drop_folder.take();
        let (down, pos) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.interact_pos()));
        if !down {
            let d = self.folder_drag.take().expect("Ziehen läuft");
            if d.active
                && let Some(dest) = target
            {
                match self.move_target_ok(&d.path, &dest) {
                    Ok(()) => self.ask_move_folder(&d.path, &dest),
                    Err(why) => self.set_status(tr!("Ordner nicht verschoben: {why}", why), true),
                }
            }
            return;
        }
        let Some(p) = pos else { return };
        if !d.active {
            if (p - d.start).length() < 6.0 {
                return;
            }
            if let Some(d) = &mut self.folder_drag {
                d.active = true;
            }
        }
        let Some(d) = &self.folder_drag else { return };
        let name = d.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let (text, ok) = match &target {
            Some(t) => {
                let dir = t.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                match self.move_target_ok(&d.path, t) {
                    Ok(()) => (tr!("„{name}“ nach „{dir}“ verschieben", name, dir).to_string(), true),
                    Err(why) => (tr!("„{name}“: {why}", name, why).to_string(), false),
                }
            }
            None => (tr!("„{name}“ – auf einen Ordner ziehen", name).to_string(), false),
        };
        ctx.set_cursor_icon(if ok { CursorIcon::Move } else if target.is_some() { CursorIcon::NotAllowed } else { CursorIcon::Grabbing });
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("folder-drag")));
        let galley = painter.layout_no_wrap(text, FontId::proportional(font::BODY), st::TEXT);
        let r = Rect::from_min_size(p + Vec2::new(16.0, 12.0), galley.size() + Vec2::new(16.0, 10.0));
        painter.rect_filled(r, 6.0, st::SURFACE_ACTIVE);
        painter.rect_stroke(r, 6.0, Stroke::new(1.0, if ok { st::ACCENT } else { st::FAINT }), StrokeKind::Inside);
        painter.galley(r.min + Vec2::new(8.0, 5.0), galley, st::TEXT);
        ctx.request_repaint();
    }

    fn ask_move_folder(&mut self, src: &Path, dest: &Path) {
        let shots = self.folders.iter().filter(|f| path_under(&f.path, src)).map(|f| f.groups).sum();
        let error = src.file_name().map(|n| dest.join(n)).filter(|t| t.exists()).map(|t| tr!("Im Ziel gibt es schon einen Ordner „{n}“ – nichts wird überschrieben.", n = t.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).to_string());
        self.folder_dialog = Some(FolderDialog::Move { src: src.to_path_buf(), dest: dest.to_path_buf(), shots, error });
    }

    pub(super) fn ask_new_folder(&mut self, parent: &Path) {
        self.folder_dialog = Some(FolderDialog::New { parent: parent.to_path_buf(), name: String::new(), focus: true, error: None });
    }

    pub(super) fn ask_delete_folder(&mut self, folder: &Path) {
        let (files, dirs, more) = count_entries(folder);
        let shots = self.folders.iter().filter(|f| path_under(&f.path, folder)).map(|f| f.groups).sum();
        let trash = fotocore::os::has_trash(folder);
        self.folder_dialog = Some(FolderDialog::Delete { folder: folder.to_path_buf(), files, dirs, shots, more, trash, error: None });
    }

    pub(super) fn ui_folder_dialog(&mut self, ctx: &egui::Context) {
        let mut action = 0; // 1 = ausführen, 2 = abbrechen
        match &mut self.folder_dialog {
            None => return,
            Some(FolderDialog::New { parent, name, focus, error }) => {
                let check = check_name(name).err();
                fotocore::ui_kit::dialog(ctx, "new-folder-dialog", 440.0, false, |ui| {
                    ui.label(RichText::new(tr!("Neuer Unterordner")).font(st::semibold(font::TITLE)));
                    ui.add_space(space::XS);
                    ui.label(RichText::new(parent.display().to_string()).color(st::MUTED));
                    ui.add_space(space::M);
                    let r = ui.add(fotocore::ui_kit::text_field(name).hint_text(tr!("Name des Ordners")).desired_width(f32::INFINITY));
                    if *focus {
                        r.request_focus();
                        *focus = false;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && check.is_none() {
                        action = 1;
                    }
                    if let Some(e) = error.as_deref().or(check.filter(|_| !name.is_empty())) {
                        ui.add_space(space::XS);
                        ui.label(RichText::new(e).color(st::REJECT));
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(check.is_none(), egui::Button::new(RichText::new(tr!("Anlegen")).strong())).clicked() {
                            action = 1;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            action = 2;
                        }
                    });
                });
            }
            Some(FolderDialog::Move { src, dest, shots, error }) => {
                // belegter Name im Ziel: nichts überschreiben
                let blocked = src.file_name().is_some_and(|n| dest.join(n).exists());
                fotocore::ui_kit::dialog(ctx, "move-folder-dialog", 480.0, false, |ui| {
                    ui.label(RichText::new(tr!("Ordner verschieben?")).font(st::semibold(font::TITLE)));
                    ui.add_space(space::M);
                    egui::Grid::new("move-folder-grid").num_columns(2).spacing([space::S, space::XS]).show(ui, |ui| {
                        ui.label(RichText::new(tr!("Ordner")).color(st::MUTED));
                        ui.label(src.display().to_string());
                        ui.end_row();
                        ui.label(RichText::new(tr!("nach")).color(st::MUTED));
                        ui.label(dest.display().to_string());
                        ui.end_row();
                    });
                    ui.add_space(space::XS);
                    ui.label(tr!(
                        "Der Ordner wandert samt Unterordnern und {shots} Aufnahmen dorthin. Bewertungen, Stichwörter, Alben und Vorschauen ziehen mit.",
                        shots = *shots
                    ));
                    if let Some(e) = error {
                        ui.add_space(space::XS);
                        ui.label(RichText::new(e.as_str()).color(st::REJECT));
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!blocked, egui::Button::new(RichText::new(tr!("Verschieben")).strong())).clicked() {
                            action = 1;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            action = 2;
                        }
                    });
                });
            }
            Some(FolderDialog::Delete { folder, files, dirs, shots, more, trash, error }) => {
                fotocore::ui_kit::dialog(ctx, "delete-folder-dialog", 480.0, false, |ui| {
                    ui.label(RichText::new(tr!("Ordner löschen?")).font(st::semibold(font::TITLE)));
                    ui.add_space(space::XS);
                    ui.label(RichText::new(folder.display().to_string()).color(st::MUTED));
                    ui.add_space(space::M);
                    if *files == 0 && *dirs == 0 {
                        ui.label(tr!("Der Ordner ist leer."));
                    } else {
                        let what = format!("{}, {}", trn!(*files, "{n} Datei", "{n} Dateien"), trn!(*dirs, "{n} Unterordner", "{n} Unterordner"));
                        let what = if *more { tr!("mehr als {what}", what) } else { what };
                        ui.label(tr!("Darin liegen {what} – darunter {shots} Aufnahmen der Library.", what, shots = *shots));
                    }
                    ui.add_space(space::XS);
                    if *trash {
                        ui.label(RichText::new(tr!("Der Ordner wandert samt Inhalt in den Papierkorb und lässt sich dort wiederherstellen.")).strong());
                    } else {
                        ui.label(
                            RichText::new(tr!("Dieses Laufwerk hat keinen Papierkorb – fotoLib löscht hier keine Ordner. Bitte im Dateimanager löschen, wenn es wirklich weg soll."))
                                .color(st::REJECT),
                        );
                    }
                    if let Some(e) = error {
                        ui.add_space(space::XS);
                        ui.label(RichText::new(e.as_str()).color(st::REJECT));
                    }
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(*trash, egui::Button::new(RichText::new(tr!("In den Papierkorb")).strong().color(st::REJECT))).clicked() {
                            action = 1;
                        }
                        if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                            action = 2;
                        }
                    });
                });
            }
        }
        match action {
            1 => self.run_folder_dialog(),
            2 => self.folder_dialog = None,
            _ => {}
        }
    }

    fn run_folder_dialog(&mut self) {
        match self.folder_dialog.take() {
            Some(FolderDialog::New { parent, name, focus, .. }) => {
                let Ok(n) = check_name(&name) else { return };
                let path = parent.join(n);
                let res = if path.exists() { Err(tr!("Diesen Ordner gibt es schon.").to_string()) } else { std::fs::create_dir(&path).map_err(|e| e.to_string()) };
                match res {
                    Ok(()) => {
                        log::info!("Ordner angelegt: {}", path.display());
                        self.settings.created_folders.push(path.to_string_lossy().to_string());
                        let key = folder_tree::key(&parent);
                        if !self.settings.expanded_folders.contains(&key) {
                            self.settings.expanded_folders.push(key);
                        }
                        self.settings.save();
                        self.reload_sources();
                        self.set_status(tr!("Ordner „{n}“ angelegt", n), false);
                    }
                    Err(e) => self.folder_dialog = Some(FolderDialog::New { parent, name, focus, error: Some(e) }),
                }
            }
            Some(FolderDialog::Move { src, dest, shots, .. }) => {
                let Some(name) = src.file_name() else { return };
                let target = dest.join(name);
                // Vorschau-/Analyse-Lader halten evtl. Dateien offen – kurz anhalten
                let _pause = self.loader.pause(std::time::Duration::from_secs(5));
                self.scans.retain(|s| s.started || !path_under(&s.root, &src));
                match crate::event::move_folder(Some(&self.lib), &src, &target) {
                    Ok(new) => {
                        let key = folder_tree::key(&dest);
                        if !self.settings.expanded_folders.contains(&key) {
                            self.settings.expanded_folders.push(key);
                        }
                        self.after_folder_rename(&src, &new);
                        self.set_status(tr!("Ordner „{n}“ verschoben", n = name.to_string_lossy().to_string()), false);
                    }
                    Err(e) => self.folder_dialog = Some(FolderDialog::Move { src, dest, shots, error: Some(format!("{e:#}")) }),
                }
            }
            Some(FolderDialog::Delete { folder, files, dirs, shots, more, trash, .. }) => {
                if !trash || self.is_root(&folder) {
                    return;
                }
                if let Err(e) = fotocore::os::trash(&[&folder], true) {
                    let error = Some(tr!("Löschen fehlgeschlagen: {e}", e = format!("{e:#}")).to_string());
                    self.folder_dialog = Some(FolderDialog::Delete { folder, files, dirs, shots, more, trash, error });
                    return;
                }
                log::info!("Ordner in den Papierkorb: {} ({files} Dateien)", folder.display());
                self.scans.retain(|s| s.started || !path_under(&s.root, &folder));
                if let Err(e) = self.lib.forget_folder(&folder) {
                    log::warn!("Library nach Löschen von {}: {e:#}", folder.display());
                }
                self.settings.favorite_folders.retain(|f| !path_under(Path::new(f), &folder));
                self.settings.created_folders.retain(|f| !path_under(Path::new(f), &folder));
                self.settings.save();
                self.reload_sources();
                self.reload_albums();
                self.faces.reload_all();
                self.face_cache.clear();
                if matches!(&self.source, Some(Source::Folder(p)) if path_under(p, &folder)) {
                    self.source = None;
                    self.groups.clear();
                    self.view.clear();
                    self.selected.clear();
                    self.title.clear();
                    self.open(Source::All);
                } else {
                    self.reload_groups(None);
                }
                let name = folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().to_string());
                self.set_status(tr!("Ordner „{name}“ in den Papierkorb verschoben", name), false);
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        assert_eq!(check_name("  Urlaub 2024 "), Ok("Urlaub 2024"));
        assert!(check_name("").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("Was?").is_err());
        assert!(check_name("Ende.").is_err());
        assert!(check_name("con").is_err());
        assert!(check_name("COM1.txt").is_err());
        assert_eq!(check_name("Computer"), Ok("Computer"));
    }

    #[test]
    fn counts_files_and_dirs() {
        let d = std::env::temp_dir().join(format!("fotorating-folderops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        std::fs::write(d.join("x.jpg"), b"1").unwrap();
        std::fs::write(d.join("a").join("y.jpg"), b"1").unwrap();
        assert_eq!(count_entries(&d), (2, 2, false));
        let _ = std::fs::remove_dir_all(&d);
    }
}
