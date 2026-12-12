//! Test-Hook `FOTORATING_SCROLL_SHOTS=<ordner>`: prüft das Scrollen der Galerie beim Wechsel
//! von einem großen Ordner auf „Alle Fotos“ (nur für Tests, am besten mit einer synthetischen
//! Library in einer eigenen `APPDATA`/`LOCALAPPDATA`). Ablauf:
//! 1. Ordner `FOTORATING_SCROLL_FOLDER` öffnen (sonst die Startquelle), ein Foto bei drei Vierteln
//!    der Liste auswählen und dorthin scrollen – Bildschirmfoto `scroll-1-ordner`.
//! 2. Auf „Alle Fotos“ wechseln (wie der Klick in der Seitenleiste), 150 Frames beobachten –
//!    `scroll-2-alle-sofort`, `scroll-3-alle-spaeter`.
//! 3. 90 Frames lang das Mausrad über der Galerie drehen (eingespeiste Ereignisse), dann
//!    90 Frames nichts tun – läuft die Galerie nach?
//! 4. Hintergrund-Aktualisierung wie beim Sidecar-Abgleich (`refresh_view`), 40 Frames –
//!    bleibt die Galerie stehen? `scroll-4-nach-abgleich`.
//! 5. Wieder den Ordner öffnen, dann „Alle Fotos“ und im selben Zug ein Foto bei zwei Dritteln
//!    auswählen (wie „Foto zeigen“ über MCP): Die Galerie wird größer und springt weit nach
//!    unten – sie muss danach stillstehen (120 Frames), `scroll-5-sprung`.
//!
//! Jeder Frame kommt mit Scroll-Offset, aktuellem Foto, Länge der Ansicht, Inhaltshöhe und
//! Frame-Dauer nach `<ordner>\scroll.csv`; Zusammenfassungen stehen im Log. Danach beendet sich
//! das Programm. Es wird nichts in Sidecars geschrieben.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::db::Source;

use super::{App, Mode};

pub(super) struct ScrollShots {
    dir: PathBuf,
    folder: Option<PathBuf>,
    phase: usize,
    at: Instant,
    frame: u32,
    started: Instant,
    csv: String,
    /// Eingespeiste Eingaben für die nächsten Frames
    input: VecDeque<Vec<egui::Event>>,
    /// Offset am Anfang der Phase (für die Zusammenfassung)
    base: f32,
}

const PHASES: [&str; 7] = ["start", "ordner", "wechsel", "rad", "abgleich", "ordner2", "sprung"];

impl ScrollShots {
    pub(super) fn from_env() -> Option<ScrollShots> {
        let dir = PathBuf::from(std::env::var_os("FOTORATING_SCROLL_SHOTS")?);
        let folder = std::env::var_os("FOTORATING_SCROLL_FOLDER").map(PathBuf::from);
        let now = Instant::now();
        Some(ScrollShots { dir, folder, phase: 0, at: now, frame: 0, started: now, csv: "phase;frame;t_ms;frame_ms;offset;cur;len;hoehe\n".into(), input: VecDeque::new(), base: 0.0 })
    }
}

impl App {
    /// Eingespeiste Mausrad-Ereignisse des Hooks (aus `raw_input_hook`).
    pub(super) fn scroll_shot_input(&mut self, raw: &mut egui::RawInput) {
        if let Some(s) = &mut self.scroll_shots
            && let Some(ev) = s.input.pop_front()
        {
            raw.events.extend(ev);
        }
    }

    pub(super) fn run_scroll_shots(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.scroll_shots else { return };
        ctx.request_repaint();
        s.frame += 1;
        let off = self.grid_scroll.0;
        let frame_ms = self.frame_log.last_total.as_secs_f64() * 1000.0;
        let t = s.at.elapsed().as_millis();
        let _ = writeln!(s.csv, "{};{};{t};{frame_ms:.1};{off:.1};{};{};{:.0}", PHASES.get(s.phase).unwrap_or(&"ende"), s.frame, self.cur, self.view.len(), self.grid_layout.height);
        let shot = |ctx: &egui::Context, dir: &PathBuf, name: &str| {
            let path = dir.join(format!("{name}.png"));
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        };
        // laufend sichern (auch wenn der Lauf abgebrochen wird)
        if s.frame % 30 == 0 {
            let _ = std::fs::write(s.dir.join("scroll.csv"), &s.csv);
        }
        let next = |s: &mut ScrollShots, off: f32| {
            let _ = std::fs::write(s.dir.join("scroll.csv"), &s.csv);
            s.phase += 1;
            s.frame = 0;
            s.at = Instant::now();
            s.base = off;
        };
        match s.phase {
            0 if s.started.elapsed() > Duration::from_millis(1500) => {
                let folder = s.folder.clone();
                next(s, off);
                if let Some(f) = folder {
                    self.open(Source::Folder(f));
                }
                self.mode = Mode::Grid;
                let pos = self.view.len() * 3 / 4;
                self.set_cur(pos, false, false);
                log::info!("Scroll-Prüfung: Ordner mit {} Aufnahmen, aktuelles Foto {pos}", self.view.len());
            }
            1 if s.at.elapsed() > Duration::from_millis(2500) => {
                shot(ctx, &s.dir, "scroll-1-ordner");
                log::info!("Scroll-Prüfung: Ordner, Offset {off:.0}, aktuelles Foto {}", self.cur);
                next(s, off);
                self.open(Source::All);
                log::info!("Scroll-Prüfung: Alle Fotos geöffnet, {} Aufnahmen, aktuelles Foto {}", self.view.len(), self.cur);
            }
            2 => {
                if s.frame == 3 {
                    shot(ctx, &s.dir, "scroll-2-alle-sofort");
                }
                if s.frame == 120 {
                    shot(ctx, &s.dir, "scroll-3-alle-spaeter");
                }
                if s.frame >= 150 {
                    log::info!("Scroll-Prüfung: nach dem Wechsel Offset {:.0} → {off:.0}", s.base);
                    next(s, off);
                    // Mausrad über der Galerie: 90 Frames je eine Raste nach unten
                    let p = ctx.content_rect().center();
                    for k in 0..180 {
                        let mut ev = vec![egui::Event::PointerMoved(p)];
                        if k < 90 {
                            ev.push(egui::Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Line,
                                delta: egui::vec2(0.0, -1.0),
                                phase: egui::TouchPhase::Move,
                                source: egui::MouseWheelSource::Unknown,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                        s.input.push_back(ev);
                    }
                }
            }
            3 if s.input.is_empty() => {
                log::info!("Scroll-Prüfung: Mausrad Offset {:.0} → {off:.0}", s.base);
                next(s, off);
                // wie der Sidecar-Abgleich im Hintergrund
                self.refresh_view(None);
            }
            4 => {
                if s.frame == 30 {
                    shot(ctx, &s.dir, "scroll-4-nach-abgleich");
                }
                if s.frame >= 40 {
                    log::info!("Scroll-Prüfung: nach Hintergrund-Abgleich Offset {:.0} → {off:.0}", s.base);
                    let folder = s.folder.clone();
                    next(s, off);
                    if let Some(f) = folder {
                        self.open(Source::Folder(f));
                    }
                }
            }
            5 if s.frame >= 60 => {
                next(s, off);
                self.open(Source::All);
                let pos = self.view.len() * 2 / 3;
                self.set_cur(pos, false, false);
                log::info!("Scroll-Prüfung: Alle Fotos mit Sprung zu Foto {pos}");
            }
            6 => {
                if s.frame == 100 {
                    shot(ctx, &s.dir, "scroll-5-sprung");
                }
                if s.frame >= 120 {
                    log::info!("Scroll-Prüfung: nach dem Sprung Offset {:.0} → {off:.0}", s.base);
                    let path = s.dir.join("scroll.csv");
                    if let Err(e) = std::fs::write(&path, &s.csv) {
                        log::warn!("{}: {e}", path.display());
                    }
                    s.phase += 1;
                }
            }
            p if p >= PHASES.len() && s.at.elapsed() > Duration::from_millis(500) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
