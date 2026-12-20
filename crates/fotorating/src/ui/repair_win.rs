//! Fenster „Bild reparieren“ (`fotoedit::RepairWindow`) in fotoLib: aus dem Einzelbild für
//! ein Foto, aus der Galerie für alle markierten. Gespeicherte Reparaturen werden neu
//! eingelesen und als Aktivität mit Rückgängig festgehalten.
//!
//! Screenshot-Hook: `FOTORATING_REPAIR_SHOT=<ordner>` öffnet das Fenster für die ersten
//! Fotos der Ansicht und speichert `repair_standard.png`, `repair_advanced.png` (Reiter
//! „Erweitert“) und `repair_crop.png` (Reiter „Drehen & Zuschneiden“ mit offenem Rahmen);
//! speichert nichts an den Fotos.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eframe::egui;
use fotocore::activity::{self, Item, Kind, Record, Undo};
use fotocore::tr;
use fotoedit::RepairEvent;

use super::{App, GOLD};
use crate::style as st;

impl App {
    /// Reparaturfenster für die Aufnahmen `targets` öffnen (angezeigte Datei, keine Videos).
    pub(super) fn open_repair(&mut self, ctx: &egui::Context, targets: &[usize]) {
        let (files, labels): (Vec<PathBuf>, Vec<fotocore::xmp::Labels>) = targets
            .iter()
            .filter_map(|&i| Some((self.display_path(i)?, self.groups.get(i)?.labels)))
            .filter(|(p, _)| !matches!(fotocore::group::kind_of(p), Some(fotocore::group::Kind::Video)))
            .unzip();
        if files.is_empty() {
            return self.set_status(tr!("Keine Fotos zum Bearbeiten ausgewählt"), true);
        }
        self.repair = Some(fotoedit::RepairWindow::open(ctx, files).with_labels(labels));
    }

    pub(super) fn ui_repair(&mut self, ctx: &egui::Context) {
        self.run_repair_shot(ctx);
        let Some(w) = &mut self.repair else { return };
        w.show(ctx, fotoedit::Colors { accent: st::ACCENT, line: GOLD });
        let events = w.take_events();
        if !w.is_open() {
            self.repair = None;
        }
        let mut changed = false;
        for ev in events {
            let (dest, overwritten, backup) = match ev {
                RepairEvent::Saved { dest, overwritten, backup } => (dest, overwritten, backup),
                // Sterne/Markierung aus dem Fenster: wie eine Bewertung dieser Aufnahme
                RepairEvent::Labels { path, labels } => {
                    if let Some(gi) = (0..self.groups.len()).find(|&i| self.display_path(i).as_deref() == Some(path.as_path())) {
                        self.rate_one(gi, |s| s.apply(false, move |_| Box::new(move |l: &mut fotocore::xmp::Labels| *l = labels)));
                    }
                    continue;
                }
            };
            changed = true;
            self.tex.forget(&dest);
            self.infos.remove(&dest);
            let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let meta = fotocore::meta::read(&dest, false);
            // ersetzt: Originalname der Karte behalten ("" = unverändert)
            let orig = if overwritten { "" } else { name.as_str() };
            if let Err(e) = self.lib.upsert_file(&dest, &meta, orig, None) {
                log::warn!("Reparierte Datei in die Library aufnehmen: {e:#}");
            }
            let label = if overwritten { tr!("Repariert: {name}", name) } else { tr!("Repariert als Kopie: {name}", name) };
            self.set_status(label.clone(), false);
            let folder = dest.parent().map(PathBuf::from).unwrap_or_default();
            let stem = dest.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let mut rec = Record::new(activity::FOTOLIB, Kind::Edit, label);
            rec.items.push(Item::new(&folder, &stem, Some(&dest)));
            rec.undo = Some(Undo::FileEdited { file: dest, backup });
            self.log_record(rec);
        }
        if changed {
            self.reload_groups(None);
        }
    }

    /// Test: `FOTORATING_REPAIR_SHOT=<ordner>` – siehe Modul-Doku.
    fn run_repair_shot(&mut self, ctx: &egui::Context) {
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: Mutex<Option<Instant>> = Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_REPAIR_SHOT").map(PathBuf::from) else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        let step = STEP.load(Ordering::SeqCst);
        let mut next = || {
            *at = Some(Instant::now());
            STEP.store(step + 1, Ordering::SeqCst);
        };
        match step {
            0 if t > 2.5 => {
                let targets: Vec<usize> = self.view.iter().take(3).copied().collect();
                self.open_repair(ctx, &targets);
                next();
            }
            1 if t > 6.0 => {
                super::settings_win::shot(ctx, dir.join("repair_standard.png"));
                next();
            }
            2 if t > 1.0 => {
                if let Some(w) = &mut self.repair {
                    w.shot_advanced();
                }
                next();
            }
            3 if t > 3.0 => {
                super::settings_win::shot(ctx, dir.join("repair_advanced.png"));
                next();
            }
            4 if t > 1.0 => {
                if let Some(w) = &mut self.repair {
                    w.shot_crop();
                }
                next();
            }
            5 if t > 3.0 => {
                if let Some(w) = &mut self.repair {
                    w.shot_start_crop();
                }
                next();
            }
            6 if t > 1.0 => {
                super::settings_win::shot(ctx, dir.join("repair_crop.png"));
                next();
            }
            7 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}
