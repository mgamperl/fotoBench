//! Screenshot-Hook `FOTORATING_OPEN_SHOTS=<ordner>`: prüft „Öffnen in“ (nur für Tests der
//! Oberfläche). Öffnet die Einstellungen im Tab „Programme“, nimmt die auf diesem Rechner
//! gefundenen bekannten Programme auf (wie „+ Programm hinzufügen“) plus ein eigenes ohne
//! Pfad, nimmt den Tab auf, dann das Kontextmenü eines Fotos und den Inhalt des Untermenüs
//! „Öffnen in“ und beendet das Programm. Die Menüs stehen dabei in einem festen Bereich
//! (dieselben Funktionen wie beim Rechtsklick): egui öffnet Kontextmenüs an der Maus, und
//! im Test gibt es keine. Schreibt die Programme in die Einstellungen – nur mit eigener
//! Test-`APPDATA` verwenden. Gestartet wird nichts.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use fotocore::open_with::{self, KNOWN, Tool};

use super::settings_win::{self, Tab};
use super::{App, Mode};

pub(super) struct OpenShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    /// Gerade gezeigtes Menü: 1 = Kontextmenü, 2 = „Öffnen in“ (bleibt bis zum nächsten
    /// Schritt stehen, denn die Aufnahme kommt erst mit dem folgenden Bild).
    show: u8,
}

impl OpenShots {
    pub(super) fn from_env() -> Option<OpenShots> {
        let dir = std::env::var_os("FOTORATING_OPEN_SHOTS")?;
        Some(OpenShots { dir: PathBuf::from(dir), step: 0, at: Instant::now(), show: 0 })
    }
}

impl App {
    pub(super) fn run_open_shots(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.open_shots else { return };
        ctx.request_repaint();
        let (t, dir, step, show) = (s.at.elapsed(), s.dir.clone(), s.step, s.show);
        if show > 0 && !self.view.is_empty() {
            let gi = self.view[0];
            egui::Area::new(egui::Id::unique("open-in-shot")).fixed_pos(egui::pos2(420.0, 120.0)).show(ctx, |ui| {
                egui::Frame::menu(ui.style()).show(ui, |ui| {
                    ui.set_width(260.0);
                    if show == 1 {
                        self.photo_menu(ui);
                    } else if let Some(p) = self.display_path(gi) {
                        self.open_in_menu(ui, &p, &[gi]);
                    }
                });
            });
        }
        let next = |app: &mut App, show: u8| {
            if let Some(s) = &mut app.open_shots {
                s.step += 1;
                s.at = Instant::now();
                s.show = show;
            }
        };
        match step {
            0 if self.view.len() >= 2 && t > Duration::from_millis(2500) => {
                self.mode = Mode::Grid;
                self.open_settings(Tab::Programs);
                next(self, 0);
            }
            1 if t > Duration::from_millis(1500) => {
                self.settings.open_tools.clear();
                for k in KNOWN {
                    if let Some(p) = open_with::detect(k) {
                        self.settings.open_tools.push(Tool { exe: p, ..Tool::from_known(k) });
                    }
                }
                self.settings.open_tools.push(Tool { name: "Eigenes Programm".into(), ..Tool::default() });
                next(self, 0);
            }
            2 if t > Duration::from_millis(1500) => {
                settings_win::shot(ctx, dir.join("1-programme.png"));
                next(self, 0);
            }
            3 if t > Duration::from_millis(1000) => {
                self.settings_win.open = false;
                self.set_cur(0, false, false);
                next(self, 1);
            }
            4 if t > Duration::from_millis(1500) => {
                settings_win::shot(ctx, dir.join("2-kontextmenue.png"));
                next(self, 1);
            }
            5 if t > Duration::from_millis(1000) => next(self, 2),
            6 if t > Duration::from_millis(1500) => {
                settings_win::shot(ctx, dir.join("3-oeffnen-in.png"));
                next(self, 2);
            }
            7 if t > Duration::from_millis(1500) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
