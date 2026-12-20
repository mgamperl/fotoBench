//! Reiter „Aktivität“: Verlauf der Änderungen (Bewertung, Farbe, Stichwörter, Gesichter,
//! Personen, Alben, Verschieben) aus [`fotocore::activity`] mit Vorschaubildern, Sprung zum
//! Foto bzw. Album und „Rückgängig“ je Eintrag; Strg+Z macht die letzte Änderung rückgängig.
//!
//! Das Rückgängigmachen läuft in einem eigenen Thread (Sidecars schreiben, Dateien
//! zurückverschieben). Davor wartet es, bis der Bewertungs-Writer und der Gesichter-Worker
//! alles geschrieben haben – sonst träfe Strg+Z gleich nach einer Änderung die vorletzte.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{self, Rect, RichText, Sense, Vec2};
use fotocore::activity::{self, Entry, Item, Kind, PhotoState, Record, Undo};
use fotocore::theme::{font, space};
use fotocore::xmp::{ColorLabel, Labels};
use fotocore::{tr, trn};

use super::{App, Mode, Source};
use crate::style as st;

/// Einträge je Seite.
const PAGE: usize = 100;
/// Kantenlänge der Vorschaubilder (Punkte).
const THUMB: f32 = 56.0;

#[derive(Default)]
pub(super) struct ActivityUi {
    entries: Vec<Entry>,
    /// Liste neu laden (beim nächsten Anzeigen)
    dirty: bool,
    loaded: bool,
    more: bool,
    kind: Option<Kind>,
    /// Strg+Z gedrückt: sobald alles geschrieben ist, den letzten Eintrag rückgängig machen
    want_last: Option<Instant>,
    running: Option<(String, Receiver<Result<activity::Undone, String>>)>,
}

/// Auswahl im Filter (Art, Anzeigename).
fn kinds() -> [(Option<Kind>, &'static str); 9] {
    [
        (None, tr!("Alle")),
        (Some(Kind::Rating), Kind::Rating.label()),
        (Some(Kind::Color), Kind::Color.label()),
        (Some(Kind::Keywords), Kind::Keywords.label()),
        (Some(Kind::Faces), Kind::Faces.label()),
        (Some(Kind::Person), tr!("Personen")),
        (Some(Kind::AlbumAdd), tr!("Alben")),
        (Some(Kind::Move), Kind::Move.label()),
        (Some(Kind::Edit), Kind::Edit.label()),
    ]
}

/// `JJJJ-MM-TTTHH:MM:SS` → „14:03“ (heute) bzw. „20.12.2026 14:03“.
fn when(at: &str) -> String {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (date, time) = at.split_once('T').unwrap_or((at, ""));
    let hm = time.get(..5).unwrap_or(time);
    if date == today {
        return hm.to_string();
    }
    let p: Vec<&str> = date.split('-').collect();
    if p.len() == 3 { format!("{}.{}.{} {hm}", p[2], p[1], p[0]) } else { at.to_string() }
}

impl App {
    // ----- Aufzeichnen ------------------------------------------------------

    /// Stand einer Aufnahme vor einer Änderung (für [`activity::Undo::Photos`]).
    pub(super) fn photo_state(&self, i: usize, labels: Labels, color: ColorLabel, keywords: &[String]) -> Option<PhotoState> {
        let g = &self.groups[i];
        PhotoState::diff(
            &g.folder,
            &g.stem,
            &g.extensions(),
            &g.members.iter().filter(|m| m.kind == fotocore::library::Kind::Jpeg).map(|m| m.path.clone()).collect::<Vec<_>>(),
            (labels, g.labels),
            (color, g.color),
            (keywords, &g.keywords),
        )
    }

    /// Änderung an Aufnahmen protokollieren (`states` aus [`App::photo_state`]).
    pub(super) fn log_photos(&mut self, kind: Kind, label: String, states: Vec<PhotoState>) {
        if states.is_empty() {
            return;
        }
        let mut rec = Record::new(activity::FOTOLIB, kind, label);
        rec.items = states.iter().map(|s| self.item_of(Path::new(&s.folder), &s.stem)).collect();
        rec.undo = Some(Undo::Photos { photos: states });
        self.log_record(rec);
    }

    /// Eintrag speichern und die Liste beim nächsten Anzeigen neu laden.
    pub(super) fn log_record(&mut self, rec: Record) {
        activity::record_or_log(&self.lib, &rec);
        self.activity.dirty = true;
    }

    /// Aufnahme als Eintrag (mit angezeigter Datei als Vorschaubild).
    pub(super) fn item_of(&self, folder: &Path, stem: &str) -> Item {
        let path = self
            .groups
            .iter()
            .find(|g| g.folder == folder && g.stem.eq_ignore_ascii_case(stem))
            .and_then(|g| g.display(false).map(Path::to_path_buf))
            .or_else(|| self.file_of(&folder.to_string_lossy(), stem));
        Item::new(folder, stem, path.as_deref())
    }

    /// Eine Datei der Aufnahme aus der Library (Bild vor Video).
    fn file_of(&self, folder: &str, stem: &str) -> Option<PathBuf> {
        self.lib
            .conn
            .query_row(
                "SELECT path FROM files WHERE folder = ?1 AND stem = ?2 COLLATE NOCASE ORDER BY kind = 'video', path LIMIT 1",
                [folder, stem],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .map(PathBuf::from)
    }

    // ----- Rückgängig -------------------------------------------------------

    /// Strg+Z: letzte Änderung rückgängig machen (wartet, bis alles geschrieben ist).
    pub(super) fn undo_last(&mut self) {
        if self.activity.running.is_some() {
            self.set_status(tr!("Rückgängig läuft noch …"), false);
            return;
        }
        self.activity.want_last = Some(Instant::now());
    }

    /// Einen Eintrag rückgängig machen (Thread).
    pub(super) fn start_undo(&mut self, ctx: &egui::Context, id: i64, label: String) {
        if self.activity.running.is_some() {
            return;
        }
        let writes = self.writer.pending();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        log::info!("Rückgängig: {label}");
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(30);
            while writes.load(Ordering::SeqCst) > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let r = fotocore::library::Library::open_default().and_then(|lib| activity::undo(&lib, id)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.set_status(tr!("Mache rückgängig: {what} …", what = label), false);
        self.activity.running = Some((label, rx));
    }

    /// Jeden Frame: Strg+Z ausführen, sobald alles geschrieben ist; Ergebnis übernehmen.
    pub(super) fn poll_activity(&mut self, ctx: &egui::Context) {
        if let Some(t) = self.activity.want_last {
            let idle = self.writer.pending().load(Ordering::SeqCst) == 0 && !self.faces.busy();
            if idle || t.elapsed() > Duration::from_secs(10) {
                self.activity.want_last = None;
                match activity::last_undoable(&self.lib) {
                    Ok(Some(e)) => self.start_undo(ctx, e.id, e.label),
                    Ok(None) => self.set_status(tr!("Nichts zum Rückgängigmachen"), false),
                    Err(e) => self.set_status(format!("{e:#}"), true),
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        let Some((label, rx)) = &self.activity.running else { return };
        let label = label.clone();
        let res = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(tr!("Abgebrochen").to_string()),
        };
        self.activity.running = None;
        self.activity.dirty = true;
        match res {
            Ok(done) => {
                let kind = done.kind;
                if done.errors.is_empty() {
                    self.set_status(tr!("Rückgängig gemacht: {what}", what = label), false);
                } else {
                    for e in &done.errors {
                        log::warn!("Rückgängig „{label}“: {e}");
                    }
                    self.set_status(trn!(done.errors.len(), "Rückgängig gemacht, {n} Hinweis: {e}", "Rückgängig gemacht, {n} Hinweise, z. B.: {e}", e = done.errors[0].clone()), true);
                }
                if matches!(kind, Some(Kind::Move)) {
                    self.selected.clear();
                    self.reload_sources();
                }
                if matches!(kind, Some(Kind::Keywords)) {
                    self.reload_nsfw();
                }
                for f in &done.files {
                    self.tex.forget(f);
                    self.infos.remove(f);
                }
                self.reload_albums();
                self.faces.reload_all();
                self.face_cache.clear();
                self.reload_groups(None);
            }
            Err(e) => self.set_status(tr!("Rückgängig fehlgeschlagen: {e}", e), true),
        }
    }

    /// Text für Tooltip und Knopf: was Strg+Z rückgängig machen würde.
    fn undo_hint(&self) -> String {
        match self.activity.entries.iter().find(|e| e.can_undo && e.undone.is_none()) {
            Some(e) => tr!("Strg+Z: „{what}“ rückgängig machen", what = e.label),
            None => tr!("Strg+Z: letzte Änderung rückgängig machen").to_string(),
        }
    }

    // ----- Reiter -----------------------------------------------------------

    fn reload_activity(&mut self) {
        match activity::list(&self.lib, PAGE, self.activity.kind, None) {
            Ok(v) => {
                self.activity.more = v.len() == PAGE;
                self.activity.entries = v;
            }
            Err(e) => self.set_status(tr!("Aktivitäten lesen: {e}", e = format!("{e:#}")), true),
        }
        self.activity.loaded = true;
        self.activity.dirty = false;
    }

    fn load_more_activity(&mut self) {
        let before = self.activity.entries.last().map(|e| e.id);
        match activity::list(&self.lib, PAGE, self.activity.kind, before) {
            Ok(v) => {
                self.activity.more = v.len() == PAGE;
                self.activity.entries.extend(v);
            }
            Err(e) => self.set_status(format!("{e:#}"), true),
        }
    }

    /// Foto im Einzelbild öffnen (Ordner der Aufnahme als Quelle).
    fn open_activity_item(&mut self, it: &Item) {
        let path = if it.path.is_empty() { self.file_of(&it.folder, &it.stem) } else { Some(PathBuf::from(&it.path)) };
        let Some(p) = path.filter(|p| p.exists()).or_else(|| self.file_of(&it.folder, &it.stem)) else {
            self.set_status(tr!("{shot} ist nicht mehr in der Library", shot = it.stem.clone()), true);
            return;
        };
        self.pending_select = Some(p.clone());
        self.try_select();
        if self.pending_select.is_some()
            && let Some(dir) = p.parent()
        {
            self.open(Source::Folder(dir.to_path_buf()));
        }
        self.mode = Mode::Loupe;
    }

    pub(super) fn ui_activity(&mut self, ui: &mut egui::Ui) {
        if !self.activity.loaded || self.activity.dirty {
            self.reload_activity();
        }
        let ctx = ui.ctx().clone();
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            ui.add_space(space::M);
            ui.label(RichText::new(tr!("Aktivität")).font(st::semibold(font::TITLE)).color(st::TEXT));
            ui.add_space(space::M);
            let cur = self.activity.kind;
            let name = kinds().iter().find(|(k, _)| *k == cur).map(|(_, n)| *n).unwrap_or_default();
            egui::ComboBox::from_id_salt("aktivitaet-art").selected_text(name).show_ui(ui, |ui| {
                for (k, n) in kinds() {
                    if ui.selectable_label(cur == k, n).clicked() {
                        self.activity.kind = k;
                        self.activity.dirty = true;
                    }
                }
            });
            if ui.button(tr!("Neu laden")).clicked() {
                self.activity.dirty = true;
            }
            let busy = self.activity.running.is_some() || self.activity.want_last.is_some();
            if ui.add_enabled(!busy, egui::Button::new(tr!("Letzte rückgängig"))).on_hover_text(self.undo_hint()).clicked() {
                self.undo_last();
            }
            if busy {
                ui.spinner();
            }
        });
        ui.label(
            RichText::new(tr!("Änderungen an Bewertungen, Farben, Stichwörtern, Gesichtern, Personen und Alben sowie verschobene Fotos. „Rückgängig“ stellt den Stand davor wieder her – spätere Änderungen an denselben Fotos werden dabei überschrieben."))
                .font(st::body(font::SMALL))
                .color(st::MUTED),
        );
        ui.separator();
        if self.activity.entries.is_empty() {
            ui.add_space(space::L);
            ui.label(RichText::new(tr!("Noch keine Aktivitäten. Ab jetzt erscheint hier jede Änderung.")).color(st::MUTED));
            return;
        }
        let mut open_item: Option<Item> = None;
        let mut open_album: Option<i64> = None;
        let mut undo: Option<(i64, String)> = None;
        let mut more = false;
        let busy = self.activity.running.is_some();
        let entries = std::mem::take(&mut self.activity.entries);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for e in &entries {
                let undone = e.undone.is_some();
                let text = if undone { st::MUTED } else { st::TEXT };
                ui.horizontal(|ui| {
                    ui.set_min_height(THUMB + space::XS);
                    ui.add_sized([110.0, THUMB], egui::Label::new(RichText::new(when(&e.at)).font(st::body(font::CAPTION)).color(st::MUTED)))
                        .on_hover_text(format!("{} · {}", e.at.replace('T', " "), e.program));
                    let kind = e.kind.map(Kind::label).unwrap_or("?");
                    ui.add_sized([90.0, THUMB], egui::Label::new(RichText::new(kind).font(st::semibold(font::CAPTION)).color(st::MUTED)));
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 120.0).max(200.0));
                        let mut label = RichText::new(&e.label).color(text);
                        if undone {
                            label = label.strikethrough();
                        }
                        ui.label(label);
                        if let Some((id, name)) = &e.album {
                            let shown = if name.is_empty() { tr!("(Album gelöscht)").to_string() } else { tr!("Album „{name}“", name = name.clone()) };
                            if ui.add_enabled(!name.is_empty(), egui::Link::new(shown)).on_hover_text(tr!("Album öffnen")).clicked() {
                                open_album = Some(*id);
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = space::XS;
                            for it in &e.items {
                                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(THUMB), Sense::click());
                                if ui.is_rect_visible(rect) {
                                    let path = (!it.path.is_empty()).then(|| PathBuf::from(&it.path));
                                    self.resort_thumb(ui, path.as_deref(), Rect::from_center_size(rect.center(), Vec2::splat(THUMB)));
                                }
                                if resp.on_hover_text(tr!("{shot} – im Einzelbild öffnen\n{dir}", shot = it.stem.clone(), dir = it.folder.clone())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    open_item = Some(it.clone());
                                }
                            }
                            if e.item_count > e.items.len() {
                                ui.label(RichText::new(format!("+{}", e.item_count - e.items.len())).color(st::MUTED));
                            }
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(space::M);
                        if let Some(t) = &e.undone {
                            ui.label(RichText::new(tr!("rückgängig gemacht")).font(st::body(font::SMALL)).color(st::MUTED)).on_hover_text(when(t));
                        } else if e.can_undo {
                            if ui
                                .add_enabled(!busy, egui::Button::new(tr!("Rückgängig")))
                                .on_hover_text(tr!("Stand vor dieser Änderung wiederherstellen. Spätere Änderungen an denselben Fotos gehen dabei verloren."))
                                .clicked()
                            {
                                undo = Some((e.id, e.label.clone()));
                            }
                        }
                    });
                });
                ui.separator();
            }
            if self.activity.more && ui.button(tr!("Ältere laden")).clicked() {
                more = true;
            }
        });
        self.activity.entries = entries;
        if more {
            self.load_more_activity();
        }
        if let Some((id, label)) = undo {
            self.start_undo(&ctx, id, label);
        }
        if let Some(it) = open_item {
            self.open_activity_item(&it);
        }
        if let Some(id) = open_album {
            self.query = Default::default();
            self.open(Source::Album(id));
            self.mode = Mode::Grid;
        }
    }

    /// Test: `FOTORATING_ACTIVITY_SHOT=<png>` öffnet den Reiter „Aktivität“, speichert ein
    /// Bildschirmfoto und beendet das Programm. Ändert nichts.
    pub(super) fn run_activity_shot(&mut self, ctx: &egui::Context) {
        use std::sync::Mutex;
        use std::sync::atomic::AtomicU32;
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<Instant>> = Mutex::new(None);
        let Some(png) = std::env::var_os("FOTORATING_ACTIVITY_SHOT") else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        match STEP.load(Ordering::SeqCst) {
            0 if t > 2.0 => {
                self.mode = Mode::Activity;
                *at = Some(Instant::now());
                STEP.store(1, Ordering::SeqCst);
            }
            1 if t > 2.0 => {
                let path = PathBuf::from(png);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                *at = Some(Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::when;

    #[test]
    fn time_format() {
        assert_eq!(when("2001-02-03T04:05:06"), "03.02.2001 04:05");
        let today = chrono::Local::now().format("%Y-%m-%dT12:34:56").to_string();
        assert_eq!(when(&today), "12:34");
    }
}
