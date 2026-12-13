//! Dialog „Ereignis zum Ordner“: Ereignis im Ordnernamen hinzufügen oder ändern (samt
//! passendem Video-Ordner) und danach Library, Favoriten und Aufklappzustand nachziehen.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Key, RichText};
use fotocore::theme::{font, space};
use fotocore::tr;

use crate::db::Source;
use crate::event;
use crate::style as st;

use super::{App, EventDialog};

impl App {
    pub(super) fn open_event_dialog(&mut self, folder: &Path) {
        let name = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let (base, ev) = event::split_name(&name);
        let video = event::video_counterpart(folder);
        // Vorschläge: zuletzt in fotoSync verwendete Ereignisse und Ereignisse anderer Ordner
        let mut suggestions = event::recent_visible_events(&self.lib);
        for f in &self.folders {
            if let Some(n) = f.path.file_name() {
                let e = event::split_name(&n.to_string_lossy()).1;
                if !e.is_empty() && !suggestions.iter().any(|s| s.eq_ignore_ascii_case(&e)) {
                    suggestions.push(e);
                }
            }
        }
        suggestions.truncate(40);
        self.event_dialog = Some(EventDialog {
            folder: folder.to_path_buf(),
            base,
            original: ev.clone(),
            event: ev,
            with_video: video.is_some(),
            video,
            suggestions,
            error: None,
            focus: true,
        });
    }

    pub(super) fn ui_event_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.event_dialog else { return };
        let mut action = 0; // 1 = umbenennen, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "event-dialog", 460.0, false, |ui| {
            ui.label(RichText::new(if d.original.is_empty() { tr!("Ereignis hinzufügen") } else { tr!("Ereignis ändern") }).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(d.folder.display().to_string()).color(st::MUTED));
            ui.add_space(space::M);
            let r = ui.add(fotocore::ui_kit::text_field(&mut d.event).hint_text(tr!("z. B. Weihnachtsmarkt")).desired_width(f32::INFINITY));
            if d.focus {
                r.request_focus();
                d.focus = false;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                action = 1;
            }
            let typed = d.event.trim().to_lowercase();
            let matches: Vec<String> =
                d.suggestions.iter().filter(|s| typed.is_empty() || s.to_lowercase().contains(&typed)).filter(|s| s.to_lowercase() != typed).take(8).cloned().collect();
            if !matches.is_empty() {
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    for s in matches {
                        if ui.small_button(&s).clicked() {
                            d.event = s;
                        }
                    }
                });
            }
            ui.add_space(space::M);
            let new = event::new_name(&d.base, &d.event);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Neuer Name:")).color(st::MUTED));
                ui.label(RichText::new(&new).strong());
            });
            if let Some(v) = &d.video {
                ui.checkbox(&mut d.with_video, tr!("Video-Ordner auch umbenennen ({path})", path = v.display()));
            }
            if let Some(e) = &d.error {
                ui.add_space(space::XS);
                ui.label(RichText::new(e).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let unchanged = d.folder.file_name().is_some_and(|n| n.to_string_lossy() == new);
                if ui.add_enabled(!unchanged, egui::Button::new(RichText::new(tr!("Umbenennen")).strong())).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.apply_event(),
            2 => self.event_dialog = None,
            _ => {}
        }
    }

    /// Führt die Umbenennung aus dem Ereignis-Dialog aus.
    fn apply_event(&mut self) {
        let Some(d) = &self.event_dialog else { return };
        let name = event::new_name(&d.base, &d.event);
        if d.folder.file_name().is_some_and(|n| n.to_string_lossy() == name) {
            self.event_dialog = None;
            return;
        }
        let (old, video, ev) = (d.folder.clone(), d.with_video.then(|| d.video.clone()).flatten(), d.event.trim().to_string());
        // Vorschau-/Analyse-Lader lesen gerade evtl. Dateien aus diesem Ordner – solange eine
        // davon offen ist, lässt Windows den Ordner nicht umbenennen
        let _pause = self.loader.pause(std::time::Duration::from_secs(5));
        let new = match event::rename_folder(Some(&self.lib), &old, &name) {
            Ok(n) => n,
            Err(e) => {
                if let Some(d) = &mut self.event_dialog {
                    d.error = Some(format!("{e:#}"));
                }
                return;
            }
        };
        self.event_dialog = None;
        self.after_folder_rename(&old, &new);
        let mut msg = tr!("Ordner umbenannt: {name}", name = new.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        if let Some(v) = video {
            match event::rename_folder(Some(&self.lib), &v, &name) {
                Ok(nv) => {
                    self.after_folder_rename(&v, &nv);
                    msg.push_str(tr!(" (Video-Ordner ebenso)"));
                }
                Err(e) => {
                    self.set_status(tr!("{msg} – Video-Ordner nicht: {e}", msg, e = format!("{e:#}")), true);
                    return;
                }
            }
        }
        log::info!("Ereignis „{ev}“: {} → {}", old.display(), new.display());
        self.set_status(msg, false);
    }

    /// Gespeicherte Pfade (Favoriten, aufgeklappte Ordner, aktuelle Quelle) nachziehen und neu laden.
    pub(super) fn after_folder_rename(&mut self, old: &Path, new: &Path) {
        let fix = |v: &mut Vec<String>| {
            for p in v.iter_mut() {
                if let Some(n) = event::replace_prefix(p, old, new) {
                    *p = n;
                }
            }
        };
        fix(&mut self.settings.favorite_folders);
        fix(&mut self.settings.expanded_folders);
        fix(&mut self.settings.created_folders);
        if let Some(l) = &self.settings.last_folder
            && let Some(n) = event::replace_prefix(l, old, new)
        {
            self.settings.last_folder = Some(n);
        }
        self.settings.save();
        self.reload_sources();
        if let Some(Source::Folder(cur)) = self.source.clone()
            && let Some(n) = event::replace_prefix(&cur.to_string_lossy(), old, new)
        {
            let keep = self.current().map(|g| g.stem.clone());
            self.open(Source::Folder(PathBuf::from(n)));
            if let Some(stem) = keep
                && let Some(pos) = self.view.iter().position(|&i| self.groups[i].stem == stem)
            {
                self.cur = pos;
                self.scroll_to_cur = true;
            }
        } else if matches!(self.source, Some(Source::Import(_))) {
            self.reload_groups(None);
        }
    }
}
