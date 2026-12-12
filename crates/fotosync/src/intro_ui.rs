//! Fenster „Einführung“ (`fotosync --ui intro`): beim ersten Start vom Dienst geöffnet, sonst
//! über das Tray-Menü „Einführung …“. Inhalt und Speichern stecken in `fotocore::intro`; hier
//! nur das Fenster und das Eintragen des Library-Ordners.
//!
//! Screenshot-Hook: `FOTOSYNC_INTRO_STEP=<0–4>` beginnt bei diesem Schritt (aufnehmen mit
//! `FOTOSYNC_SHOT=<png>`), `FOTOSYNC_PLACEHOLDER_SHOT=list|date` öffnet dazu im Schritt
//! „Erster Sync“ die Platzhalter-Liste bzw. den Datums-Assistenten des Dateinamens.

use eframe::egui::{self, Frame, Margin};
use fotocore::intro::{App, Intro, Outcome};
use fotocore::tk;

use crate::style;

const TITLE: &str = tk!("fotoSync – Einführung");

struct IntroWindow {
    intro: Intro,
    frames: u32,
}

pub fn run() -> eframe::Result {
    let title = fotocore::testmode::title(fotocore::i18n::t(TITLE));
    if crate::system::focus_existing(&title) {
        return Ok(());
    }
    let mut intro = Intro::new(App::Sync);
    if let Some(n) = std::env::var("FOTOSYNC_INTRO_STEP").ok().and_then(|s| s.parse().ok()) {
        intro.set_step(n);
    }
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([crate::ui::fit_width(820.0), crate::ui::fit_height(720.0)])
            .with_min_inner_size([560.0, 460.0])
            .with_icon(crate::ui::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "fotoSync-intro",
        options,
        Box::new(move |cc| {
            style::apply(&cc.egui_ctx);
            Ok(Box::new(IntroWindow { intro, frames: 0 }))
        }),
    )
}

impl eframe::App for IntroWindow {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        style::debug_shot(ui.ctx());
        self.frames += 1;
        if self.frames == 5
            && let Ok(what) = std::env::var("FOTOSYNC_PLACEHOLDER_SHOT")
        {
            fotocore::ui_kit::open_placeholder_list(ui.ctx(), Intro::FILE_FIELD, what == "date");
        }
        fotocore::ui_kit::test_mode_banner(ui);
        let mut out = Outcome::Open;
        egui::CentralPanel::default().frame(Frame::new().fill(style::BG).inner_margin(Margin::same(20))).show(ui, |ui| {
            out = self.intro.ui(ui);
        });
        if let Outcome::Finished { library, open_help } = out {
            if let Some(dir) = library {
                match fotocore::intro::add_library_root(&dir) {
                    Ok(()) => log::info!("Einführung: Library-Ordner {} eingetragen", dir.display()),
                    Err(e) => log::warn!("Einführung: Library-Ordner {}: {e:#}", dir.display()),
                }
            }
            if open_help && let Err(e) = fotocore::help::open(self.intro.help_page()) {
                log::warn!("Hilfe öffnen: {e:#}");
            }
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
