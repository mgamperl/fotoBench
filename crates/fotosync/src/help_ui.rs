//! Hilfefenster von fotoSync als eigenes Programmfenster (`fotosync --ui help [--tab versions]`),
//! geöffnet aus dem Tray-Menü und den Einstellungen. Inhalt: `fotocore::help_window`
//! (Handbuch, Versionen und Updates; fotoSync hat keine Tastenkürzel).
//!
//! Screenshot-Hook `FOTOSYNC_HELP_SHOT=<png>`: nimmt das Fenster nach dem Laden auf und beendet es.

use eframe::egui;
use fotocore::help_window::{HelpWindow, Tab};
use fotocore::tr;

const TITLE: &str = fotocore::tk!("fotoSync – Hilfe");

pub fn run(tab: &str) -> eframe::Result {
    if crate::system::focus_existing(fotocore::i18n::t(TITLE)) {
        return Ok(());
    }
    let mut help = HelpWindow::new(fotocore::help::Page::Sync);
    help.open_tab(if tab == "versions" { Tab::Versions } else { Tab::Manual });
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title(fotocore::i18n::t(TITLE)))
            .with_inner_size([1000.0, 760.0])
            .with_min_inner_size([620.0, 420.0])
            .with_icon(crate::ui::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "fotoSync-help",
        options,
        Box::new(move |cc| {
            crate::style::apply(&cc.egui_ctx);
            Ok(Box::new(HelpApp { help, started: std::time::Instant::now(), shot: 0 }))
        }),
    )
}

struct HelpApp {
    help: HelpWindow,
    started: std::time::Instant,
    shot: u8,
}

impl eframe::App for HelpApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        if fotocore::i18n::poll() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(fotocore::i18n::t(TITLE).into()));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(crate::style::BG).inner_margin(egui::Margin::same(12))).show(ui, |ui| {
            self.help.intro_button = true;
            self.help.ui(ui, &[], &[]);
        });
        if std::mem::take(&mut self.help.intro_clicked) {
            crate::daemon::open_intro();
        }
        self.shot_hook(ui.ctx());
    }
}

impl HelpApp {
    fn shot_hook(&mut self, ctx: &egui::Context) {
        let Some(png) = std::env::var_os("FOTOSYNC_HELP_SHOT") else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let t = self.started.elapsed().as_secs_f32();
        if self.shot == 0 && t > 3.0 {
            self.shot = 1;
            let path = std::path::PathBuf::from(png);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = std::fs::write(&path, crate::icon::png_wh(img.resolution()[0] as u32, img.resolution()[1] as u32, &raw));
            });
        } else if self.shot == 1 && t > 4.5 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let _ = tr!("Hilfe");
    }
}
