//! Screenshot-Hook `FOTORATING_QUALITY_SHOTS=<ordner>`: prüft die Qualitätsanzeige (nur für
//! Tests der Oberfläche). Start mit einem Ordner als Quelle (`fotolib --folder <testordner>`);
//! ist der Ordner noch nicht in der Library, wird er eingelesen. Wartet, bis alle Aufnahmen
//! gemessen sind (höchstens 3 Minuten), schreibt Werte und Begründungen ins Protokoll, nimmt
//! Galerie, Einzelbild mit Info-Spalte (ein gleichauf bestes Foto „≈“, dann ein von dir
//! gewähltes bestes) und „Serie vergleichen“ auf und beendet das Programm.
//! Es wird nichts in Sidecars geschrieben (nur die Library der Test-APPDATA).
//!
//! Testbilder: `QUALITY_TEST_IMAGES=<ordner> cargo test -p fotocore make_test_images -- --ignored`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::db::{self, Source};

use fotocore::quality::Lead;

use super::{App, Mode};

pub(super) struct QualityShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
    scanned: bool,
}

impl QualityShots {
    pub(super) fn from_env() -> Option<QualityShots> {
        let dir = std::env::var_os("FOTORATING_QUALITY_SHOTS")?;
        Some(QualityShots { dir: PathBuf::from(dir), step: 0, at: Instant::now(), taken: false, scanned: false })
    }
}

impl App {
    pub(super) fn run_quality_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 4] = ["qualitaet-1-galerie", "qualitaet-2-info", "qualitaet-3-gewaehlt", "qualitaet-4-serie"];
        let Some(s) = &mut self.quality_shots else { return };
        ctx.request_repaint();
        if s.step == 0 && !s.taken {
            // Quelle noch leer: Ordner einlesen
            if self.groups.is_empty() && !s.scanned && s.at.elapsed() > Duration::from_millis(1500) {
                s.scanned = true;
                if let Some(Source::Folder(p)) = self.source.clone() {
                    match db::scan_root(&self.lib, &p, |_, _| {}) {
                        Ok(n) => log::info!("Qualität-Prüfung: {n} Dateien eingelesen"),
                        Err(e) => log::warn!("Qualität-Prüfung: einlesen: {e:#}"),
                    }
                    self.reload_groups(None);
                }
                return;
            }
            let measured = !self.groups.is_empty() && self.groups.iter().all(|g| g.quality.is_some() || g.video().is_some());
            if !measured && s.at.elapsed() < Duration::from_secs(180) {
                return;
            }
        }
        let s = self.quality_shots.as_mut().expect("Hook aktiv");
        let loading = self.loader.busy() > 0 && s.at.elapsed() < Duration::from_secs(60);
        if !s.taken && !loading && s.at.elapsed() > Duration::from_millis(2500) {
            let (step, dir) = (s.step, s.dir.clone());
            if let Some(name) = NAMES.get(step) {
                let path = dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
                if step == 0 {
                    for (gi, g) in self.groups.iter().enumerate() {
                        let q = self.quality_of(gi);
                        log::info!("Qualität-Prüfung {}: {:?} – {}", g.stem, q.and_then(|q| q.score()), q.map(|q| super::quality_ui::tooltip(&q)).unwrap_or_default().replace('\n', " | "));
                    }
                }
                log::info!("Qualität-Prüfung {name}: Ansicht {:?}, {} im Vergleich", self.mode, self.cmp_items.len());
            }
            let s = self.quality_shots.as_mut().expect("Hook aktiv");
            s.taken = true;
            s.at = Instant::now();
        }
        let s = self.quality_shots.as_mut().expect("Hook aktiv");
        if s.taken && s.at.elapsed() > Duration::from_millis(1000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            let step = s.step;
            match step {
                1 | 2 => {
                    // Einzelbild mit Info-Spalte: zuerst ein gleichauf bestes Foto, dann das
                    // beste einer Serie mit eigener Wahl (sonst irgendein Serienfoto)
                    let want = if step == 1 { Lead::Tie } else { Lead::Chosen };
                    let standing = |i: usize| self.quality_of(i).and_then(|q| q.series_standing());
                    let pick = self
                        .view
                        .iter()
                        .position(|&i| standing(i).is_some_and(|st| st.best && st.lead == want))
                        .or_else(|| self.view.iter().position(|&i| standing(i).is_some()))
                        .unwrap_or(0);
                    self.cur = pick;
                    self.selected.clear();
                    self.mode = Mode::Loupe;
                    self.settings.show_info = true;
                }
                3 => self.compare_series(),
                n if n >= NAMES.len() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            }
        }
    }
}
