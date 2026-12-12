//! Einführung beim ersten Start (`fotocore::intro`) als Dialog in fotoLib. Sie ersetzt die
//! frühere Begrüßung: Ohne Library-Ordner führt sie durch Sync, Backup und Library, sonst
//! zeigt sie beim ersten Start nur den Überblick mit „Hilfe öffnen“. Über die Hilfe („?“)
//! lässt sie sich erneut öffnen.
//!
//! Screenshot-Hook `FOTORATING_INTRO_SHOTS=<ordner>`: nimmt alle Schritte auf
//! (`intro-0.png` … `intro-4.png`), dazu die Platzhalter-Liste und den Datums-Assistenten im
//! Schritt „Erster Sync“, die Begrüßung und – im Testmodus – die Rückfrage „Testordner
//! zurücksetzen“, und beendet fotoLib. Schreibt nichts (es wird nichts gespeichert).

use std::path::PathBuf;

use eframe::egui;
use fotocore::intro::{self, App as IntroApp, Intro, Outcome};

use super::App;

/// Läuft gerade ein anderer Screenshot-Hook? Dann keine Begrüßung.
fn other_hooks() -> bool {
    [
        "FOTORATING_SHOTS",
        "FOTORATING_FACES_SHOTS",
        "FOTORATING_VIDEO_SHOTS",
        "FOTORATING_COMPARE_SHOTS",
        "FOTORATING_QUALITY_SHOTS",
        "FOTORATING_BACKUP_SHOTS",
        "FOTORATING_SETTINGS_SHOTS",
        "FOTORATING_RESORT_SHOTS",
        "FOTORATING_DUPS_SHOTS",
        "FOTORATING_MARK_SHOT",
        "FOTORATING_MOVE_SHOTS",
        "FOTORATING_FILTER_SHOTS",
        "FOTORATING_UPDATE_SHOT",
    ]
    .iter()
    .any(|v| std::env::var_os(v).is_some())
}

/// Einführung beim Start: vollständig ohne Library-Ordner, sonst einmal die Begrüßung.
pub(super) fn first(roots: &[PathBuf]) -> Option<Intro> {
    if std::env::var_os("FOTORATING_INTRO_SHOTS").is_some() {
        return Some(Intro::new(IntroApp::Lib));
    }
    if other_hooks() {
        return None;
    }
    // Merker „Begrüßung gezeigt“ in jedem Fall setzen, damit sie nicht nach der Einführung kommt
    let first = fotocore::help::first_start("fotorating");
    if roots.is_empty() && !intro::done() {
        Some(Intro::new(IntroApp::Lib))
    } else if first && !intro::done() {
        Some(Intro::welcome_only(IntroApp::Lib))
    } else {
        None
    }
}

impl App {
    /// Einführung erneut öffnen (Hilfe-Fenster).
    pub(super) fn show_intro(&mut self) {
        self.show_help = false;
        self.intro = Some(Intro::new(IntroApp::Lib));
    }

    pub(super) fn ui_intro(&mut self, ctx: &egui::Context) {
        let Some(it) = self.intro.as_mut() else { return };
        let screen = ctx.content_rect().size();
        let size = egui::Vec2::new(760.0_f32.min(screen.x - 32.0), 560.0_f32.min(screen.y - 32.0));
        let out = fotocore::ui_kit::dialog_sized(ctx, "intro", size, |ui| it.ui(ui));
        if let Outcome::Finished { library, open_help } = out {
            self.intro = None;
            if let Some(dir) = library {
                self.start_scan(dir);
            }
            if open_help {
                self.open_manual();
            }
        }
    }

    /// Screenshot-Hook `FOTORATING_INTRO_SHOTS` (siehe Modul-Doku).
    pub(super) fn ui_intro_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_INTRO_SHOTS").map(PathBuf::from) else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        let step = STEP.load(Ordering::SeqCst);
        // je Bild: Zustand herstellen (gerade Schritte), nach 1,2 s aufnehmen (ungerade)
        let shots: [&str; 9] = ["intro-0", "intro-1", "intro-1-platzhalter", "intro-1-datum", "intro-2", "intro-3", "intro-4", "begruessung", "testmodus-zuruecksetzen"];
        let idx = (step / 2) as usize;
        if idx >= shots.len() {
            if t > 1.0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if step % 2 == 0 {
            if t < 0.8 {
                return;
            }
            let name = shots[idx];
            match name {
                "intro-0" => self.set_intro_step(0),
                "intro-1" => self.set_intro_step(1),
                "intro-1-platzhalter" => fotocore::ui_kit::open_placeholder_list(ctx, Intro::FILE_FIELD, false),
                "intro-1-datum" => fotocore::ui_kit::open_placeholder_list(ctx, Intro::FILE_FIELD, true),
                "intro-2" => self.set_intro_step(2),
                "intro-3" => self.set_intro_step(3),
                "intro-4" => self.set_intro_step(4),
                "begruessung" => self.intro = Some(Intro::welcome_only(IntroApp::Lib)),
                _ => {
                    if fotocore::testmode::active() {
                        self.intro = None;
                        fotocore::ui_kit::open_test_mode_reset(ctx);
                    } else {
                        // ohne Testmodus nichts aufzunehmen
                        STEP.store(step + 2, Ordering::SeqCst);
                        *at = Some(std::time::Instant::now());
                        return;
                    }
                }
            }
            STEP.store(step + 1, Ordering::SeqCst);
            *at = Some(std::time::Instant::now());
        } else if t > 1.2 {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{}.png", shots[idx]));
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
            });
            STEP.store(step + 1, Ordering::SeqCst);
            *at = Some(std::time::Instant::now());
        }
    }

    fn set_intro_step(&mut self, n: usize) {
        if let Some(it) = self.intro.as_mut() {
            it.set_step(n);
        }
    }
}
