//! „Kaputte Dateien suchen“ (Menü „Ansicht“): prüft alle Dateien der Library im Hintergrund
//! ([`fotocore::integrity`]) und listet die kaputten auf. Von dort lassen sie sich im Ordner
//! zeigen oder – mit der üblichen Rückfrage – in den Papierkorb legen. Hat eine Aufnahme noch
//! heile Formate (z. B. RAF neben kaputtem JPG), kommt nur die kaputte Datei weg; XMP und
//! Bewertung bleiben bei den heilen ([`crate::purge::run`]).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use eframe::egui::{self, Key, RichText, Vec2};
use fotocore::integrity::Broken;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::App;
use super::resort::short_path;
use crate::purge::Item;
use crate::style as st;

pub(super) enum BrokenDialog {
    Scanning {
        rx: mpsc::Receiver<Result<(usize, Vec<Broken>), String>>,
        progress: Arc<Mutex<(usize, usize)>>,
        cancel: Arc<AtomicBool>,
    },
    Ready {
        checked: usize,
        cancelled: bool,
        found: Vec<Broken>,
        selected: HashSet<PathBuf>,
        /// Löschen läuft: danach gelöschte Einträge aus der Liste nehmen
        purging: bool,
    },
    Failed(String),
}

impl App {
    /// Suche starten (eigener Thread, niedrige Priorität).
    pub(super) fn open_broken(&mut self) {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Mutex::new((0, 0)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c) = (progress.clone(), cancel.clone());
        let reveal = fotocore::hidden::revealed();
        std::thread::spawn(move || {
            fotocore::os::background_thread();
            let r = (|| -> anyhow::Result<(usize, Vec<Broken>)> {
                let lib = fotocore::library::Library::open_default()?;
                let files = fotocore::integrity::library_files(&lib.conn, reveal, None)?;
                drop(lib);
                let set = |d, t| *p.lock().unwrap_or_else(|e| e.into_inner()) = (d, t);
                let found = fotocore::integrity::scan(&files, &c, &set);
                let done = p.lock().unwrap_or_else(|e| e.into_inner()).0;
                log::info!("Kaputte Dateien: {} von {} geprüften Dateien", found.len(), done);
                Ok((done, found))
            })();
            let _ = tx.send(r.map_err(|e| format!("{e:#}")));
        });
        self.broken = Some(BrokenDialog::Scanning { rx, progress, cancel });
    }

    pub(super) fn ui_broken(&mut self, ctx: &egui::Context) {
        self.run_broken_shot(ctx);
        let Some(d) = &mut self.broken else { return };
        if let BrokenDialog::Scanning { rx, cancel, .. } = d {
            match rx.try_recv() {
                Ok(Ok((checked, found))) => {
                    let cancelled = cancel.load(Ordering::Relaxed);
                    *d = BrokenDialog::Ready { checked, cancelled, found, selected: HashSet::new(), purging: false }
                }
                Ok(Err(e)) => *d = BrokenDialog::Failed(e),
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(150)),
                Err(mpsc::TryRecvError::Disconnected) => *d = BrokenDialog::Failed(tr!("Suche abgebrochen").into()),
            }
        }
        let busy = self.purge_job.is_some() || self.purge_dialog.is_some();
        // nach dem Löschen: was weg ist, aus der Liste nehmen
        if let BrokenDialog::Ready { found, selected, purging, .. } = d
            && *purging
            && !busy
        {
            found.retain(|b| b.path.exists());
            selected.retain(|p| p.exists());
            *purging = false;
        }
        let mut close = false;
        let mut delete: Option<Vec<Broken>> = None;
        let mut rescan = false;
        fotocore::ui_kit::dialog_sized(ctx, "broken-files", Vec2::new(900.0, 640.0), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Kaputte Dateien")).font(st::semibold(font::TITLE)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                });
            });
            ui.label(RichText::new(tr!("Leere Dateien, Dateien mit Nullen am Anfang und Dateien ohne gültigen Dateikopf – sie lassen sich in keinem Programm öffnen. Geprüft werden alle Bilder und Videos der Library; es wird nichts verändert.")).color(st::MUTED));
            ui.add_space(space::S);
            match d {
                BrokenDialog::Scanning { progress, cancel, .. } => {
                    let (done, total) = *progress.lock().unwrap_or_else(|e| e.into_inner());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if total == 0 { tr!("Lese die Library …").to_string() } else { tr!("Prüfe {done} von {total} Dateien …", done, total) });
                    });
                    if total > 0 {
                        ui.add(egui::ProgressBar::new(done as f32 / total as f32).show_percentage());
                    }
                    ui.add_space(space::S);
                    if ui.button(tr!("Abbrechen")).on_hover_text(tr!("Suche beenden und das bis dahin Gefundene zeigen")).clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                BrokenDialog::Failed(e) => {
                    ui.label(RichText::new(tr!("Suche nicht möglich: {e}", e)).color(st::REJECT));
                }
                BrokenDialog::Ready { checked, cancelled, found, selected, purging } => {
                    let wrong = found.iter().filter(|b| !b.problem.is_broken()).count();
                    let checked = *checked;
                    let head = match found.len() - wrong {
                        0 => tr!("Keine kaputten Dateien unter {checked} geprüften.", checked),
                        n => trn!(n, "{n} kaputte Datei unter {checked} geprüften.", "{n} kaputte Dateien unter {checked} geprüften.", checked),
                    };
                    let head = match wrong {
                        0 => head,
                        n => trn!(n, "{head} Dazu {n} Datei mit falscher Endung (heil).", "{head} Dazu {n} Dateien mit falscher Endung (heil).", head),
                    };
                    ui.horizontal(|ui| {
                        ui.label(head);
                        if *cancelled {
                            ui.label(RichText::new(tr!("(abgebrochen)")).color(st::MUTED));
                        }
                        if ui.button(tr!("Neu suchen")).clicked() {
                            rescan = true;
                        }
                    });
                    ui.add_space(space::S);
                    if !found.is_empty() {
                        broken_list(ui, found, selected);
                        ui.add_space(space::S);
                        ui.horizontal(|ui| {
                            let all = selected.len() == found.len() - wrong;
                            if ui.button(if all { tr!("Keine auswählen") } else { tr!("Alle kaputten auswählen") }).clicked() {
                                if all {
                                    selected.clear();
                                } else {
                                    selected.extend(found.iter().filter(|b| b.problem.is_broken()).map(|b| b.path.clone()));
                                }
                            }
                            let n = selected.len();
                            if ui
                                .add_enabled(n > 0 && !busy, egui::Button::new(RichText::new(tr!("Ausgewählte in den Papierkorb ({n}) …", n)).color(st::REJECT)))
                                .on_hover_text(tr!("Mit Rückfrage. Hat die Aufnahme noch heile Formate, kommt nur die kaputte Datei weg – XMP, Bewertung und Stichwörter bleiben bei den heilen."))
                                .clicked()
                            {
                                delete = Some(found.iter().filter(|b| selected.contains(&b.path)).cloned().collect());
                                *purging = true;
                            }
                        });
                    }
                }
            }
        });
        if let Some(list) = delete {
            self.ask_delete_broken(list);
        }
        if rescan {
            self.open_broken();
        } else if close {
            if let Some(BrokenDialog::Scanning { cancel, .. }) = &self.broken {
                cancel.store(true, Ordering::Relaxed);
            }
            self.broken = None;
        }
    }

    /// Löschrückfrage für kaputte Dateien: je Aufnahme ein Eintrag. Sidecars nur, wenn keine
    /// heile Datei der Aufnahme bleibt.
    fn ask_delete_broken(&mut self, list: Vec<Broken>) {
        let mut items: Vec<Item> = Vec::new();
        for b in &list {
            let same = |it: &Item| it.stem.eq_ignore_ascii_case(&b.stem) && it.folder.to_string_lossy().eq_ignore_ascii_case(&b.folder.to_string_lossy());
            match items.iter_mut().find(|it| same(it)) {
                Some(it) => it.media.push(b.path.clone()),
                None => items.push(Item { folder: b.folder.clone(), stem: b.stem.clone(), media: vec![b.path.clone()], sidecars: Vec::new(), freed: 0 }),
            }
        }
        for it in &mut items {
            let keeps = list.iter().any(|b| it.media.contains(&b.path) && !b.others.is_empty());
            if !keeps {
                let exts: Vec<String> = it.media.iter().filter_map(|m| m.extension().map(|e| e.to_string_lossy().to_string())).collect();
                it.sidecars = fotocore::xmp::existing_sidecars(&it.folder, &it.stem, &exts);
                for m in &it.media {
                    for s in fotocore::group::sidecars(m, true) {
                        if !it.sidecars.iter().any(|q| q.as_os_str().eq_ignore_ascii_case(s.as_os_str())) {
                            it.sidecars.push(s);
                        }
                    }
                }
            }
        }
        let kept = list.iter().filter(|b| !b.others.is_empty()).count();
        let subtitle = if kept > 0 {
            tr!("Kaputte Dateien, die sich nicht öffnen lassen. Bei {kept} davon bleiben die heilen Formate der Aufnahme samt XMP und Bewertung erhalten.", kept)
        } else {
            tr!("Kaputte Dateien, die sich nicht öffnen lassen.").to_string()
        };
        self.ask_purge_items(items, tr!("Kaputte Dateien löschen?"), subtitle, None);
    }

    /// Test: `FOTORATING_BROKEN_SHOT=<png>` sucht kaputte Dateien, speichert ein
    /// Bildschirmfoto, sobald die Liste da ist, und beendet das Programm.
    fn run_broken_shot(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::AtomicU32;
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let Some(png) = std::env::var_os("FOTORATING_BROKEN_SHOT") else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        match STEP.load(Ordering::SeqCst) {
            0 if t > 2.0 => {
                self.open_broken();
                STEP.store(1, Ordering::SeqCst);
            }
            1 if matches!(self.broken, Some(BrokenDialog::Ready { .. } | BrokenDialog::Failed(_))) => {
                if let Some(BrokenDialog::Ready { found, selected, .. }) = &mut self.broken {
                    selected.extend(found.iter().filter(|b| b.problem.is_broken()).take(1).map(|b| b.path.clone()));
                }
                *at = Some(std::time::Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 1.0 => {
                let path = PathBuf::from(png);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                *at = Some(std::time::Instant::now());
                STEP.store(3, Ordering::SeqCst);
            }
            3 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

/// Tabelle: Auswahl, Datei, Problem, Größe, heile Formate, „Im Ordner zeigen“.
fn broken_list(ui: &mut egui::Ui, found: &[Broken], selected: &mut HashSet<PathBuf>) {
    let h = (ui.available_height() - 40.0).max(120.0);
    egui::ScrollArea::vertical().max_height(h).auto_shrink([false, true]).show(ui, |ui| {
        egui::Grid::new(ui.scope_id().with("kaputt")).num_columns(5).striped(true).spacing([space::M, space::XS]).show(ui, |ui| {
            for b in found {
                let mut on = selected.contains(&b.path);
                // falsch benannte Dateien sind heil: nie zum Löschen anbieten
                if ui
                    .add_enabled(b.problem.is_broken(), egui::Checkbox::without_text(&mut on))
                    .on_disabled_hover_text(tr!("Die Datei ist in Ordnung, nur die Endung passt nicht – wird nicht gelöscht"))
                    .changed()
                {
                    if on {
                        selected.insert(b.path.clone());
                    } else {
                        selected.remove(&b.path);
                    }
                }
                ui.label(short_path(&b.path, 3)).on_hover_text(b.path.display().to_string());
                ui.label(RichText::new(b.text()).color(if b.problem.is_broken() { st::REJECT } else { st::MUTED }));
                ui.label(RichText::new(fotocore::size_text(b.size)).color(st::MUTED));
                ui.horizontal(|ui| {
                    if ui.button(tr!("Im Ordner zeigen")).clicked()
                        && let Err(e) = fotocore::os::reveal(&b.path)
                    {
                        log::warn!("Im Ordner zeigen: {e:#}");
                    }
                    if !b.others.is_empty() {
                        let names: Vec<String> = b.others.iter().map(|p| fotocore::group::ext_label(p)).collect();
                        ui.label(RichText::new(tr!("{names} heil", names = names.join(", "))).color(st::PICK))
                            .on_hover_text(tr!("Diese Formate der Aufnahme sind in Ordnung und bleiben beim Löschen samt XMP und Bewertung erhalten"));
                    }
                });
                ui.end_row();
            }
        });
    });
}
