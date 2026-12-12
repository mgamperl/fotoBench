//! Screenshot-Hook `FOTORATING_AI_SHOTS=<ordner>` für die KI-Bewertung: schaltet die
//! Berechnung ein (Modell aus `FOTOFACES_MODELS` bzw. `%APPDATA%\fotoSync\models`), nimmt die
//! Statusleiste während der Berechnung auf, danach die Galerie gefiltert auf „KI-Schärfe bis
//! 30 %“, die Auswahl „Szene“ (Gruppe „Szene (KI)“), den Filterdialog „KI-Qualität“ und ein
//! Foto mit Info-Spalte (Zeile „Szene“). Danach „Bildqualität neu berechnen“ für den Ordner der
//! Testfotos: Rückfrage (erzwungen, sonst erst ab `recompute::ASK_FROM` Fotos), Statusleiste
//! während der Neuberechnung und nach dem Abschluss; dann beendet sich das Programm. Nur mit
//! eigener Scratch-`APPDATA` und Testfotos verwenden. Die Szene jedes Fotos steht danach im Log.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eframe::egui;
use fotocore::filter::{self, Cond};

use super::{App, Mode};
use super::filters::FieldEdit;

impl App {
    pub(super) fn run_ai_shots(&mut self, ctx: &egui::Context) {
        static STATE: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_AI_SHOTS").map(PathBuf::from) else { return };
        ctx.request_repaint_after(Duration::from_millis(200));
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let (step, at) = st.get_or_insert((0, Instant::now()));
        let t = at.elapsed();
        let shot = |name: &str| {
            let path = dir.join(format!("{name}.png"));
            let _ = std::fs::create_dir_all(&dir);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        };
        let next = |step: &mut u32, at: &mut Instant| {
            *step += 1;
            *at = Instant::now();
        };
        let p = self.ai.progress();
        match *step {
            0 => {
                self.ai.enabled.store(true, std::sync::atomic::Ordering::Relaxed);
                if (p.running && p.stage == "Bewerten" && p.done > 0) || t > Duration::from_secs(180) {
                    shot("1-statusleiste");
                    next(step, at);
                }
            }
            1 if t > Duration::from_secs(1) && ((!p.running && p.total > 0 && p.done >= p.total) || t > Duration::from_secs(600)) => {
                log::info!("KI-Bewertung im Hook: {} / {} Fotos, {:.2} s je Foto, {}", p.done, p.total, p.secs_per_photo, p.device);
                self.query.conds = vec![Cond::range("ai_sharp", None, Some(0.3))];
                self.filter_bar = true;
                self.open(crate::db::Source::All);
                next(step, at);
            }
            2 if t > Duration::from_secs(4) => {
                shot("2-filter-ki-schaerfe");
                next(step, at);
            }
            // Auswahldialog zuerst: der Dialog behält sonst die Höhe des kleineren Bereichsdialogs
            3 if t > Duration::from_secs(1) => {
                if let Some(f) = filter::field("scene") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            4 if t > Duration::from_secs(2) => {
                shot("3-dialog-szene");
                // Ergebnis je Foto ins Log (Prüfung der Einordnung)
                for g in &self.groups {
                    if let Ok(Some(r)) = fotocore::quality_ai::get(&self.lib.conn, &g.folder.to_string_lossy(), &g.stem) {
                        let sc = r.scene.map(|s| format!("{} {:.0} %", s.title(), s.conf * 100.0)).unwrap_or_default();
                        log::info!("KI-Szene {}: {sc}", g.stem);
                    }
                }
                next(step, at);
            }
            5 if t > Duration::from_secs(1) => {
                if let Some(f) = filter::field("ai_quality") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            6 if t > Duration::from_secs(2) => {
                shot("4-dialog-ki-qualitaet");
                next(step, at);
            }
            7 if t > Duration::from_secs(1) => {
                // ein Foto mit Szene „Tier“ (sonst das erste) im Einzelbild mit Info-Spalte
                self.field_edit = None;
                self.query.conds = Vec::new();
                self.open(crate::db::Source::All);
                let conn = &self.lib.conn;
                let groups = &self.groups;
                let animal = |i: usize| {
                    let g = &groups[i];
                    fotocore::quality_ai::get(conn, &g.folder.to_string_lossy(), &g.stem).ok().flatten().and_then(|r| r.scene).is_some_and(|s| s.key == "animal")
                };
                self.cur = self.view.iter().position(|&i| animal(i)).unwrap_or(0);
                self.selected.clear();
                self.mode = Mode::Loupe;
                self.settings.show_info = true;
                next(step, at);
            }
            8 if t > Duration::from_secs(3) => {
                shot("5-info-szene");
                next(step, at);
            }
            9 if t > Duration::from_secs(2) => {
                // „Bildqualität neu berechnen“ für den Ordner der Testfotos (wie im Ordnerbaum)
                self.mode = Mode::Grid;
                if let Some(g) = self.groups.first() {
                    let name = g.folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    self.recompute(fotocore::quality_redo::Scope::Folder(g.folder.to_string_lossy().to_string()), format!("Ordner „{name}“ samt Unterordnern"), true);
                }
                next(step, at);
            }
            10 if self.recompute_ask.is_some() && t > Duration::from_secs(2) => {
                shot("6-rueckfrage-neu-berechnen");
                next(step, at);
            }
            11 if t > Duration::from_secs(1) => {
                self.confirm_recompute();
                next(step, at);
            }
            12 if t > Duration::from_secs(2) => {
                shot("7-neu-berechnen-laeuft");
                next(step, at);
            }
            13 if t > Duration::from_secs(1) && (!self.recompute_busy() || t > Duration::from_secs(600)) => {
                let open = fotocore::quality_redo::open_counts(&self.lib.conn).unwrap_or_default();
                log::info!("Neu berechnen im Hook: offen klassisch {}, KI {}", open.0, open.1);
                next(step, at);
            }
            14 if t > Duration::from_secs(1) => {
                shot("8-neu-berechnet");
                next(step, at);
            }
            15 if t > Duration::from_secs(2) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
