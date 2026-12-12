//! Screenshot-Hook `FOTORATING_SELECT_SHOTS=<ordner>`: prüft das Markieren mit der Tastatur
//! in der Galerie (nur für Tests der Oberfläche). Speist echte Tastenereignisse ein – sie
//! laufen also durch dieselbe Auswertung der Modifikatoren wie gedrückte Tasten –, nimmt
//! nach jedem Schritt ein PNG auf und beendet das Programm. Braucht mindestens sechs Fotos;
//! es wird nichts geschrieben.
//!
//! Ablauf: erstes Bild, zweimal Umschalt+→ (drei markiert), dann → (nur eins) und
//! Strg+↓ (zwei markiert: das Bild und das darunter), zuletzt Pos1 und Umschalt+↓ (alles bis
//! zum Bild eine Zeile tiefer).
//! Danach C (Vergleich der markierten Bilder), ↓ (aktives Bild eine Reihe tiefer) und
//! Umschalt+↓ (aktives Bild gegen das nächste getauscht), dann das Einzelbild (Filmstreifen).
//! Im Einzelbild: zweites Bild, zweimal Umschalt+→ (drei im Filmstreifen markiert), C (Vergleich
//! der drei), Umschalt+→ (viertes Bild dazu), C zurück und Bild auf (eine Zoomstufe ein).
//! Markierung, Vergleichsbilder, aktives Bild und Zoom stehen im Log.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers};

use super::{App, Mode, View};

pub(super) struct SelectShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

impl SelectShots {
    pub(super) fn from_env() -> Option<SelectShots> {
        let dir = std::env::var_os("FOTORATING_SELECT_SHOTS")?;
        Some(SelectShots { dir: PathBuf::from(dir), step: 0, at: Instant::now(), taken: true })
    }
}

/// Tastendruck als Ereignis in die Eingabe dieses Frames.
fn press(ctx: &egui::Context, key: Key, modifiers: Modifiers) {
    ctx.input_mut(|i| i.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }));
}

impl App {
    /// Läuft vor der Tastenauswertung, damit die eingespeisten Tasten im selben Frame wirken.
    pub(super) fn run_select_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 11] = [
            "auswahl-1-umschalt-rechts",
            "auswahl-2-strg-unten",
            "auswahl-3-umschalt-unten",
            "auswahl-4-vergleich",
            "auswahl-5-vergleich-unten",
            "auswahl-6-vergleich-tauschen",
            "auswahl-7-einzelbild",
            "auswahl-8-einzelbild-umschalt",
            "auswahl-9-vergleich-aus-einzelbild",
            "auswahl-10-vergleich-umschalt-rechts",
            "auswahl-11-einzelbild-bild-auf",
        ];
        let Some(s) = &self.select_shots else { return };
        ctx.request_repaint();
        if s.step == 0 {
            // erst wenn die Quelle geladen ist
            if self.view.len() < 6 || s.at.elapsed() < Duration::from_millis(2000) {
                return;
            }
            self.mode = Mode::Grid;
            self.loupe_view = View::default();
            self.set_cur(0, false, false);
            press(ctx, Key::ArrowRight, Modifiers::SHIFT);
            press(ctx, Key::ArrowRight, Modifiers::SHIFT);
            let s = self.select_shots.as_mut().expect("Hook aktiv");
            s.step = 1;
            s.at = Instant::now();
            s.taken = false;
            return;
        }
        let s = self.select_shots.as_mut().expect("Hook aktiv");
        if !s.taken && s.at.elapsed() > Duration::from_millis(2500) {
            if let Some(name) = NAMES.get(s.step - 1) {
                let path = s.dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
                let mut pos: Vec<usize> = self.selected.iter().filter_map(|g| self.view.iter().position(|v| v == g)).collect();
                pos.sort();
                log::info!("Auswahl-Prüfung {name}: aktuell {}, markiert {} an {pos:?}, {} Spalten", self.cur, self.selected.len(), self.grid_cols);
                if self.mode == Mode::Compare {
                    let items: Vec<usize> = self.cmp_items.iter().filter_map(|g| self.view.iter().position(|v| v == g)).collect();
                    log::info!("Auswahl-Prüfung {name}: Vergleich {items:?}, aktiv {}, {} Spalten", self.cmp_active, self.cmp_cols);
                }
                if self.mode == Mode::Loupe {
                    log::info!("Auswahl-Prüfung {name}: Einzelbild, Zoom {:?}", self.loupe_view.scale);
                }
            }
            s.taken = true;
            s.at = Instant::now();
        }
        let s = self.select_shots.as_mut().expect("Hook aktiv");
        let mut to_loupe = false;
        if s.taken && s.at.elapsed() > Duration::from_millis(1000) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                2 => {
                    press(ctx, Key::ArrowRight, Modifiers::NONE);
                    press(ctx, Key::ArrowDown, Modifiers::COMMAND);
                }
                3 => {
                    press(ctx, Key::Home, Modifiers::NONE);
                    press(ctx, Key::ArrowDown, Modifiers::SHIFT);
                }
                4 => press(ctx, Key::C, Modifiers::NONE),
                5 => press(ctx, Key::ArrowDown, Modifiers::NONE),
                6 => press(ctx, Key::ArrowDown, Modifiers::SHIFT),
                7 => to_loupe = true,
                8 => {
                    self.set_cur(1, false, false);
                    press(ctx, Key::ArrowRight, Modifiers::SHIFT);
                    press(ctx, Key::ArrowRight, Modifiers::SHIFT);
                }
                9 => press(ctx, Key::C, Modifiers::NONE),
                10 => press(ctx, Key::ArrowRight, Modifiers::SHIFT),
                11 => {
                    press(ctx, Key::C, Modifiers::NONE);
                    press(ctx, Key::PageUp, Modifiers::NONE);
                }
                n if n > NAMES.len() => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                _ => {}
            }
        }
        if to_loupe {
            // Einzelbild mit Filmstreifen (aktuelles Bild mittig)
            self.leave_compare();
            self.mode = Mode::Loupe;
        }
    }
}
