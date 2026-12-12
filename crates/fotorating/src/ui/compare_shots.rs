//! Screenshot-Hook `FOTORATING_COMPARE_SHOTS=<ordner>`: prüft die Tastenkürzel des Vergleichs
//! (nur für Tests der Oberfläche). Ruft dieselben Funktionen wie die Tasten auf, nimmt nach
//! jedem Schritt ein PNG auf und beendet das Programm. Braucht mindestens sechs Fotos in der
//! geöffneten Quelle. Geschrieben wird nur ein Pick auf das erste Bild (Sidecar im
//! Testordner, also nur mit Testdateien verwenden).
//!
//! Ablauf: aus der Galerie zwei Bilder vergleichen und mit Strg+→ auf sechs erweitern,
//! Strg+Leertaste (Fokuspunkte), Leertaste (Mitte), Leertaste (einpassen) + dreimal Strg+←,
//! P mit Auto-Weiter (das zweite Bild wird aktiv, Ergebnis im Log), C (zurück in die Galerie).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use super::nav::CmpZoom;
use super::{App, Mode, View};

pub(super) struct CompareShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

impl CompareShots {
    pub(super) fn from_env() -> Option<CompareShots> {
        let dir = std::env::var_os("FOTORATING_COMPARE_SHOTS")?;
        Some(CompareShots { dir: PathBuf::from(dir), step: 0, at: Instant::now(), taken: false })
    }
}

impl App {
    pub(super) fn run_compare_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 6] =
            ["vergleich-1-sechs", "vergleich-2-fokus", "vergleich-3-mitte", "vergleich-4-drei", "vergleich-5-pick-weiter", "vergleich-6-zurueck"];
        let Some(s) = &mut self.compare_shots else { return };
        ctx.request_repaint();
        if s.step == 0 && self.mode != Mode::Compare {
            // erst wenn die Quelle geladen ist: Vergleich aus der Galerie öffnen (wie C)
            if self.view.len() < 6 || s.at.elapsed() < Duration::from_millis(1500) {
                return;
            }
            self.mode = Mode::Grid;
            self.loupe_view = View::default();
            self.selected.clear();
            self.cur = 0;
            self.enter_compare();
            // viermal Strg+→
            for _ in 0..4 {
                self.compare_add();
            }
            let s = self.compare_shots.as_mut().expect("Hook aktiv");
            s.at = Instant::now();
            return;
        }
        // Bilder und Fokuspunkte erst fertig laden lassen (Debug-Build dekodiert langsam), höchstens 90 s
        let loading = self.loader.busy() > 0 && s.at.elapsed() < Duration::from_secs(90);
        if !s.taken && !loading && s.at.elapsed() > Duration::from_millis(3000) {
            if let Some(name) = NAMES.get(s.step) {
                let path = s.dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
                log::info!(
                    "Vergleich-Prüfung {name}: Ansicht {:?}, {} Bilder, Zoom {:?}",
                    self.mode,
                    self.cmp_items.len(),
                    self.cmp_zoom
                );
            }
            s.taken = true;
            s.at = Instant::now();
        }
        let s = self.compare_shots.as_mut().expect("Hook aktiv");
        // eine Sekunde nach der Aufnahme weiter (das Bild kommt mit einem späteren Frame)
        if s.taken && s.at.elapsed() > Duration::from_millis(1000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                1 => self.compare_zoom(CmpZoom::Focus),
                2 => self.compare_zoom(CmpZoom::Center),
                3 => {
                    self.compare_zoom(CmpZoom::Center);
                    for _ in 0..3 {
                        self.compare_remove();
                    }
                }
                4 => {
                    // Auto-Weiter im Vergleich: Pick auf das erste Bild macht das zweite aktiv
                    self.cmp_active = 0;
                    self.settings.auto_advance = true;
                    self.toggle_pick(fotocore::xmp::Pick::Accepted);
                    log::info!("Vergleich-Prüfung Auto-Weiter: aktiv nach Pick {} (erwartet 1)", self.cmp_active);
                }
                5 => self.leave_compare(),
                n if n >= NAMES.len() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            }
        }
    }
}
