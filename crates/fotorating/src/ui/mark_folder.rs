//! Ganzen Ordner (samt Unterordnern) zum Löschen vormerken oder die Vormerkung aufheben
//! (Kontextmenü im Ordnerbaum). Es wird nur die Markierung „zu löschen“ in die Sidecars
//! geschrieben – gelöscht wird erst über „Vorgemerkte jetzt löschen“.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Key, RichText};
use fotocore::library::{path_under, Library};
use fotocore::theme::{font, space};
use fotocore::{tr, trn};
use fotocore::xmp::{Labels, Pick};
use rusqlite::params;

use super::App;
use crate::style as st;
use crate::writer;

/// Aufnahme im Ordner: Dateiendungen, JPGs, gespeicherte Bewertung
struct Shot {
    folder: PathBuf,
    stem: String,
    exts: Vec<String>,
    jpegs: Vec<PathBuf>,
    labels: Labels,
}

pub(super) struct MarkFolderDialog {
    folder: PathBuf,
    /// true = vormerken, false = Vormerkung aufheben
    mark: bool,
    /// Aufnahmen, deren Markierung sich ändert
    shots: Vec<Shot>,
    /// Aufnahmen im Ordner insgesamt
    total: usize,
    /// davon mit Sternen oder Pick (Hinweis beim Vormerken)
    rated: usize,
}

/// Alle Aufnahmen unter `folder` aus der Library (ohne ausgeblendete).
fn shots_under(lib: &Library, folder: &Path) -> anyhow::Result<Vec<Shot>> {
    let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
    // `!` als Escape-Zeichen (der Backslash steckt im Pfad)
    let like = format!("{}\\%", f.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
    let mut st = lib.conn.prepare(
        "SELECT f.folder, f.stem, f.ext, f.kind, f.path, COALESCE(l.rating, 0), COALESCE(l.pick, 0), COALESCE(l.to_delete, 0)
         FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         WHERE f.kind != 'other' AND (f.folder = ?1 OR f.folder LIKE ?2 ESCAPE '!')
         ORDER BY f.folder, f.stem",
    )?;
    let hidden = if fotocore::hidden::revealed() { fotocore::hidden::Hidden::default() } else { fotocore::hidden::Hidden::load(&lib.conn)? };
    let mut map: HashMap<(String, String), Shot> = HashMap::new();
    let mut order = Vec::new();
    let rows = st.query_map(params![f, like], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, i64>(7)?,
        ))
    })?;
    for row in rows {
        let (folder, stem, ext, kind, path, rating, pick, del) = row?;
        let path = PathBuf::from(path);
        if hidden.file_hidden(&path) {
            continue;
        }
        let key = (folder.to_lowercase(), stem.to_lowercase());
        let s = map.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Shot {
                folder: PathBuf::from(&folder),
                stem: stem.clone(),
                exts: Vec::new(),
                jpegs: Vec::new(),
                labels: Labels { rating: rating.clamp(0, 5) as u8, pick: Pick::from_i64(pick), to_delete: del != 0 },
            }
        });
        s.exts.push(ext);
        if kind == "jpeg" {
            s.jpegs.push(path);
        }
    }
    Ok(order.into_iter().filter_map(|k| map.remove(&k)).collect())
}

impl App {
    /// Rückfrage öffnen: alle Aufnahmen im Ordner (mit Unterordnern) vormerken bzw. freigeben.
    pub(super) fn ask_mark_folder(&mut self, folder: &Path, mark: bool) {
        let shots = match Library::open_default().and_then(|lib| shots_under(&lib, folder)) {
            Ok(s) => s,
            Err(e) => {
                self.set_status(tr!("Ordner lesen: {e}", e = format!("{e:#}")), true);
                return;
            }
        };
        let total = shots.len();
        let rated = shots.iter().filter(|s| s.labels.rating > 0 || s.labels.pick == Pick::Accepted).count();
        let shots: Vec<Shot> = shots.into_iter().filter(|s| s.labels.to_delete != mark).collect();
        if shots.is_empty() {
            self.set_status(
                if total == 0 {
                    tr!("In diesem Ordner liegen keine Aufnahmen")
                } else if mark {
                    tr!("Alle Aufnahmen in diesem Ordner sind schon zum Löschen vorgemerkt")
                } else {
                    tr!("In diesem Ordner ist nichts zum Löschen vorgemerkt")
                },
                false,
            );
            return;
        }
        self.mark_folder = Some(MarkFolderDialog { folder: folder.to_path_buf(), mark, shots, total, rated });
    }

    pub(super) fn ui_mark_folder(&mut self, ctx: &egui::Context) {
        self.run_mark_shots(ctx);
        let Some(d) = &self.mark_folder else { return };
        let mut action = 0; // 1 = ausführen, 2 = abbrechen
        fotocore::ui_kit::dialog(ctx, "mark-folder-dialog", 500.0, false, |ui| {
            ui.label(RichText::new(if d.mark { tr!("Ganzen Ordner zum Löschen vormerken?") } else { tr!("Vormerkung im Ordner aufheben?") }).font(st::semibold(font::TITLE)));
            ui.add_space(space::XS);
            ui.label(RichText::new(d.folder.display().to_string()).color(st::MUTED));
            ui.add_space(space::M);
            let n = d.shots.len();
            let what = trn!(n, "{n} Aufnahme", "{n} Aufnahmen");
            if d.mark {
                ui.label(tr!("{what} in diesem Ordner und allen Unterordnern werden zum Löschen vorgemerkt (von {total} insgesamt).", what, total = d.total));
                ui.add_space(space::XS);
                ui.label(tr!("Gelöscht wird noch nichts – das geschieht erst mit „Vorgemerkte jetzt löschen“. Bis dahin lässt sich die Markierung einzeln oder für den ganzen Ordner wieder aufheben."));
                if d.rated > 0 {
                    ui.add_space(space::XS);
                    ui.label(RichText::new(tr!("Achtung: {n} davon haben Sterne oder ein Pick.", n = d.rated)).strong().color(st::WARNING));
                }
            } else {
                ui.label(tr!("Bei {what} in diesem Ordner und allen Unterordnern wird die Markierung „zu löschen“ entfernt.", what));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let label = if d.mark { RichText::new(tr!("Vormerken")).strong().color(st::DELETE) } else { RichText::new(tr!("Aufheben")).strong() };
                if ui.button(label).clicked() {
                    action = 1;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    action = 2;
                }
            });
        });
        match action {
            1 => self.run_mark_folder(),
            2 => self.mark_folder = None,
            _ => {}
        }
    }

    fn run_mark_folder(&mut self) {
        let Some(d) = self.mark_folder.take() else { return };
        let n = d.shots.len();
        for s in d.shots {
            self.writer.send(writer::Request {
                extra: Default::default(),
                folder: s.folder,
                stem: s.stem,
                exts: s.exts,
                jpegs: s.jpegs,
                labels: Labels::coupled(s.labels, Labels { to_delete: d.mark, ..s.labels }),
                embed_jpeg: self.settings.embed_jpeg,
            });
        }
        // geladene Aufnahmen gleich anzeigen
        for g in self.groups.iter_mut().filter(|g| path_under(&g.folder, &d.folder)) {
            g.labels = Labels::coupled(g.labels, Labels { to_delete: d.mark, ..g.labels });
        }
        log::info!("{} {n} Aufnahme(n) in {}", if d.mark { "Zum Löschen vorgemerkt:" } else { "Vormerkung aufgehoben:" }, d.folder.display());
        let what = trn!(n, "{n} Aufnahme", "{n} Aufnahmen");
        self.set_status(if d.mark { tr!("{what} zum Löschen vorgemerkt", what) } else { tr!("Vormerkung bei {what} aufgehoben", what) }, false);
    }

    /// Test: `FOTORATING_MARK_SHOT=<png>` + `FOTORATING_MARK_FOLDER=<ordner>` öffnet die
    /// Rückfrage, speichert ein Bildschirmfoto, merkt vor und beendet sich.
    fn run_mark_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let (Some(png), Some(folder)) = (std::env::var_os("FOTORATING_MARK_SHOT"), std::env::var_os("FOTORATING_MARK_FOLDER")) else { return };
        let t = START.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        match STEP.load(Ordering::SeqCst) {
            0 if t > 2.0 => {
                self.ask_mark_folder(Path::new(&folder), true);
                STEP.store(1, Ordering::SeqCst);
            }
            1 if t > 4.0 => {
                let path = PathBuf::from(png);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 5.5 => {
                self.run_mark_folder();
                STEP.store(3, Ordering::SeqCst);
            }
            3 if t > 9.0 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
