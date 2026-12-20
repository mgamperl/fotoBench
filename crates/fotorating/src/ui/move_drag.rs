//! Fotos per Ziehen in einen anderen Ordner verschieben.
//!
//! Wer in der Galerie auf einem **ausgewählten** Foto zu ziehen beginnt, nimmt die ganze Auswahl
//! mit; außerhalb der Auswahl zieht man weiter den Auswahlrahmen auf. Losgelassen über einem
//! Ordner im Ordnerbaum, fragt fotoLib nach und verschiebt die Aufnahmen samt aller Formate und
//! Sidecars unter ihrem Namen dorthin ([`fotocore::resort::move_shots`]). Belegte Namen im
//! Ziel werden nie überschrieben.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, CursorIcon, FontId, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};
use fotocore::resort::{self, Report, SrcGroup};
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::resort::short_path;
use super::App;
use crate::style as st;

/// Ziehen der Auswahl (Koordinaten auf dem Bildschirm).
pub(super) struct PhotoDrag {
    start: Pos2,
    /// erst nach ein paar Pixeln Bewegung aktiv (sonst ein normaler Klick)
    pub(super) active: bool,
    /// Indizes in `App::groups`
    groups: Vec<usize>,
}

pub(super) enum MoveDialog {
    Ask { dest: PathBuf, shots: Vec<SrcGroup> },
    Running { dest: PathBuf, rx: Receiver<Report>, progress: Arc<Mutex<(usize, usize)>> },
    Done { dest: PathBuf, report: Report },
}

impl App {
    /// Ziehen beginnt auf einem ausgewählten Foto (aus `grid_marquee`).
    pub(super) fn start_photo_drag(&mut self, at: Pos2) {
        let mut groups: Vec<usize> = self.selected.iter().copied().collect();
        groups.sort_unstable();
        self.photo_drag = Some(PhotoDrag { start: at, active: false, groups });
    }

    pub(super) fn photo_drag_active(&self) -> bool {
        self.photo_drag.as_ref().is_some_and(|d| d.active)
    }

    /// Zeile im Ordnerbaum als Ablageziel: hervorheben, solange Fotos darüber gezogen werden.
    pub(super) fn drop_target(&mut self, ui: &egui::Ui, row: &egui::Response, folder: &Path) {
        if !self.photo_drag_active() && !self.folder_drag_active() {
            return;
        }
        let over = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| row.rect.contains(p));
        if over {
            ui.painter().rect_stroke(row.rect, 3.0, Stroke::new(2.0, st::ACCENT), StrokeKind::Inside);
            self.drop_folder = Some(folder.to_path_buf());
        }
    }

    /// Jeden Frame nach dem Zeichnen: Ziehen weiterführen bzw. beim Loslassen ablegen.
    pub(super) fn update_photo_drag(&mut self, ctx: &egui::Context) {
        self.run_move_shots(ctx);
        let mut target = self.drop_folder.take();
        let Some(d) = &mut self.photo_drag else { return };
        let (mut down, mut pos) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.interact_pos()));
        if let Some(t) = &self.move_shot {
            // Testhilfe: Mauszeiger und Ziel vorgeben
            (down, pos) = (t.down, Some(t.pos));
            target = Some(t.target.clone());
        }
        if !down {
            let drag = self.photo_drag.take().unwrap();
            if drag.active
                && let Some(dest) = target
            {
                self.ask_move(drag.groups, dest);
            }
            return;
        }
        let Some(p) = pos else { return };
        if !d.active {
            if (p - d.start).length() < 6.0 {
                return;
            }
            d.active = true;
        }
        // Mitläufer am Mauszeiger: Anzahl und Ziel
        let n = d.groups.len();
        ctx.set_cursor_icon(if target.is_some() { CursorIcon::Copy } else { CursorIcon::Grabbing });
        let text = match &target {
            Some(t) => {
                let dir = t.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                trn!(n, "{n} Foto nach „{dir}“", "{n} Fotos nach „{dir}“", dir)
            }
            None => trn!(n, "{n} Foto – auf einen Ordner ziehen", "{n} Fotos – auf einen Ordner ziehen"),
        };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("photo-drag")));
        let galley = painter.layout_no_wrap(text, FontId::proportional(font::BODY), st::TEXT);
        let r = Rect::from_min_size(p + Vec2::new(16.0, 12.0), galley.size() + Vec2::new(16.0, 10.0));
        painter.rect_filled(r, 6.0, st::SURFACE_ACTIVE);
        painter.rect_stroke(r, 6.0, Stroke::new(1.0, if target.is_some() { st::ACCENT } else { st::FAINT }), StrokeKind::Inside);
        painter.galley(r.min + Vec2::new(8.0, 5.0), galley, st::TEXT);
        ctx.request_repaint();
    }

    fn ask_move(&mut self, groups: Vec<usize>, dest: PathBuf) {
        let shots: Vec<SrcGroup> = groups
            .iter()
            .filter_map(|&gi| self.groups.get(gi))
            .filter(|g| !(fotocore::library::path_under(&g.folder, &dest) && fotocore::library::path_under(&dest, &g.folder)))
            .map(|g| SrcGroup {
                folder: g.folder.clone(),
                stem: g.stem.clone(),
                media: g.members.iter().map(|m| m.path.clone()).collect(),
                video: g.members.iter().any(|m| fotocore::group::is_video(&m.path)),
                taken: None,
            })
            .collect();
        if shots.is_empty() {
            self.set_status(tr!("Die Fotos liegen schon in diesem Ordner"), false);
            return;
        }
        self.move_dialog = Some(MoveDialog::Ask { dest, shots });
    }

    pub(super) fn ui_move_dialog(&mut self, ctx: &egui::Context) {
        let Some(dlg) = &mut self.move_dialog else { return };
        let mut close = false;
        let mut start = false;
        let mut done_ok = false;
        if let MoveDialog::Running { rx, dest, .. } = dlg {
            if let Ok(report) = rx.try_recv() {
                done_ok = report.errors.is_empty();
                *dlg = MoveDialog::Done { dest: dest.clone(), report };
            } else {
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }
        if done_ok {
            // ohne Fehler kein Ergebnisfenster – nur Statuszeile
            if let Some(MoveDialog::Done { dest, report }) = self.move_dialog.take() {
                self.after_move(&dest, &report);
            }
            return;
        }
        let dlg = self.move_dialog.as_ref().unwrap();
        fotocore::ui_kit::dialog(ctx, "move-dialog", 520.0, false, |ui| match dlg {
            MoveDialog::Ask { dest, shots } => {
                let n = shots.len();
                ui.label(RichText::new(trn!(n, "{n} Aufnahme verschieben?", "{n} Aufnahmen verschieben?")).font(st::semibold(font::TITLE)));
                ui.add_space(space::XS);
                ui.label(RichText::new(tr!("nach {dir}", dir = dest.display())).color(st::MUTED));
                let files: usize = shots.iter().map(|s| s.media.len()).sum();
                let from: std::collections::BTreeSet<String> = shots.iter().map(|s| short_path(&s.folder, 2)).collect();
                ui.add_space(space::S);
                let src = if from.len() == 1 { from.iter().next().cloned().unwrap_or_default() } else { tr!("{n} Ordnern", n = from.len()) };
                ui.label(tr!(
                    "{files} Dateien aus {src} – alle Formate und Sidecars ziehen mit, Namen bleiben. Gibt es im Ziel schon eine Aufnahme gleichen Namens, bleibt diese liegen.",
                    files,
                    src
                ));
                ui.add_space(space::M);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new(tr!("Verschieben")).strong())).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        start = true;
                    }
                    if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            }
            MoveDialog::Running { progress, dest, .. } => {
                let (n, t) = *progress.lock().unwrap();
                ui.label(RichText::new(tr!("Verschiebe nach {dir} …", dir = short_path(dest, 2))).font(st::semibold(font::BODY)));
                ui.add_space(space::XS);
                ui.add(egui::ProgressBar::new(if t > 0 { n as f32 / t as f32 } else { 0.0 }).text(format!("{n} / {t}")));
            }
            MoveDialog::Done { report, .. } => {
                ui.label(RichText::new(tr!("{n} verschoben – mit Hinweisen", n = report.moved)).font(st::semibold(font::TITLE)));
                ui.add_space(space::S);
                let lines: Vec<(fotocore::ui_kit::Status, String)> = report.errors.iter().map(|e| (fotocore::ui_kit::Status::Warn, e.clone())).collect();
                fotocore::ui_kit::log_lines(ui, "move-errors", &lines, 240.0);
                ui.add_space(space::M);
                if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            }
        });
        if start {
            self.start_move();
        }
        if close {
            if let Some(MoveDialog::Done { dest, report }) = self.move_dialog.take() {
                self.after_move(&dest, &report);
            }
            self.move_dialog = None;
        }
    }

    fn start_move(&mut self) {
        if let Some(MoveDialog::Ask { dest, shots }) = self.move_dialog.take() {
            let (tx, rx) = mpsc::channel();
            let progress = Arc::new(Mutex::new((0, shots.len())));
            let p2 = progress.clone();
            let d2 = dest.clone();
            std::thread::spawn(move || {
                let lib = fotocore::library::Library::open_default().ok();
                let rep = resort::move_shots(&shots, &d2, lib.as_ref(), |n, t, _| *p2.lock().unwrap() = (n, t));
                log::info!("Verschieben nach {}: {} verschoben, {} übersprungen, {} Fehler", d2.display(), rep.moved, rep.skipped, rep.errors.len());
                let _ = tx.send(rep);
            });
            self.move_dialog = Some(MoveDialog::Running { dest, rx, progress });
        }
    }

    fn after_move(&mut self, dest: &Path, report: &Report) {
        if !report.moved_shots.is_empty() {
            use fotocore::activity;
            let n = report.moved_shots.len();
            let label = trn!(n, "{n} Aufnahme nach {dir} verschoben", "{n} Aufnahmen nach {dir} verschoben", dir = short_path(dest, 2));
            let mut rec = activity::Record::new(activity::FOTOLIB, activity::Kind::Move, label);
            rec.items = report
                .moved_shots
                .iter()
                .map(|(_, stem, names)| activity::Item::new(dest, stem, names.iter().find(|f| !fotocore::group::is_video(Path::new(f))).or(names.first()).map(|f| dest.join(f)).as_deref()))
                .collect();
            rec.undo = Some(activity::Undo::Moved { dest: dest.to_path_buf(), shots: report.moved_shots.clone() });
            self.log_record(rec);
        }
        if report.moved > 0 {
            self.set_status(
                trn!(report.moved, "{n} Aufnahme nach {dir} verschoben", "{n} Aufnahmen nach {dir} verschoben", dir = short_path(dest, 2)),
                false,
            );
        }
        self.selected.clear();
        self.reload_sources();
        self.reload_albums();
        self.faces.reload_all();
        self.face_cache.clear();
        self.reload_groups(None);
    }

    /// Test: `FOTORATING_MOVE_SHOTS=<ordner>` + `FOTORATING_MOVE_SRC=<quelle>` +
    /// `FOTORATING_MOVE_TARGET=<ziel>` öffnet die Quelle, wählt alles aus, „zieht“ es auf das Ziel
    /// (1_drag.png), lässt los (2_ask.png), verschiebt (3_done.png) und beendet sich.
    /// Nur mit Testdaten verwenden – es wird wirklich verschoben.
    fn run_move_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let (Some(dir), Some(src), Some(target)) =
            (std::env::var_os("FOTORATING_MOVE_SHOTS"), std::env::var_os("FOTORATING_MOVE_SRC"), std::env::var_os("FOTORATING_MOVE_TARGET"))
        else {
            return;
        };
        let dir = PathBuf::from(dir);
        let t = START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
        ctx.request_repaint_after(Duration::from_millis(100));
        let shot = |name: &str| {
            let path = dir.join(name);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
            });
        };
        match STEP.load(Ordering::SeqCst) {
            0 if t > 1.5 => {
                self.open(super::Source::Folder(PathBuf::from(&src)));
                STEP.store(1, Ordering::SeqCst);
            }
            1 if t > 4.0 => {
                self.selected = self.view.iter().copied().collect();
                let pos = ctx.content_rect().center();
                self.start_photo_drag(pos - Vec2::splat(20.0));
                self.move_shot = Some(MoveShot { pos, down: true, target: PathBuf::from(&target) });
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 5.0 => {
                shot("1_drag.png");
                STEP.store(3, Ordering::SeqCst);
            }
            3 if t > 6.0 => {
                if let Some(m) = &mut self.move_shot {
                    m.down = false;
                }
                STEP.store(4, Ordering::SeqCst);
            }
            4 if t > 6.5 => {
                self.move_shot = None;
                shot("2_ask.png");
                STEP.store(5, Ordering::SeqCst);
            }
            5 if t > 9.0 => {
                self.start_move();
                STEP.store(6, Ordering::SeqCst);
            }
            6 if t > 12.5 => {
                shot("3_done.png");
                STEP.store(7, Ordering::SeqCst);
            }
            7 if t > 13.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

/// Vorgegebener Mauszeiger für [`App::run_move_shots`].
pub(super) struct MoveShot {
    pos: Pos2,
    down: bool,
    target: PathBuf,
}
