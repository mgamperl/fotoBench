//! Screenshot-Hook für das Fenster „Update verfügbar“.
//!
//! `FOTORATING_UPDATE_SHOT=<png>` schreibt einen Update-Status mit einer erfundenen neueren
//! Version und Beispiel-Versionshinweisen, nimmt das Fenster auf und beendet fotoLib.
//! Schreibt in `%APPDATA%\fotoSync\update-status.json`: nur mit eigener Test-`APPDATA`.

use std::path::PathBuf;

use eframe::egui;

use super::App;

impl App {
    pub(super) fn ui_update_shot(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(png) = std::env::var_os("FOTORATING_UPDATE_SHOT") else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        match STEP.load(Ordering::SeqCst) {
            0 if t > 1.0 => {
                let st = fotocore::update::Status {
                    checked_at: chrono::Utc::now().timestamp(),
                    available: Some("9.9.9".into()),
                    url: "https://github.com/example/fotoBench/releases/tag/v9.9.9".into(),
                    notes: "### New\n- Search filters: the image quality values are now split into four sections.\n- fotoLib shows new versions with their release notes when it opens.\n\n### Fixed\n- Updates: fotoSync also checks shortly after every start.\n\n**Full Changelog**: https://github.com/example/fotoBench/compare/v9.9.8...v9.9.9".into(),
                    ..Default::default()
                };
                if let Err(e) = st.save() {
                    log::warn!("Test-Update-Status: {e:#}");
                }
                *at = Some(std::time::Instant::now());
                STEP.store(1, Ordering::SeqCst);
            }
            1 if t > 4.0 => {
                let path = PathBuf::from(png);
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
                });
                *at = Some(std::time::Instant::now());
                STEP.store(2, Ordering::SeqCst);
            }
            2 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
