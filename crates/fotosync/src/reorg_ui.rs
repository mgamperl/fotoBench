//! Fenster „Ordner prüfen und umbenennen“.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, RichText, ViewportCommand};

use crate::config::Config;
use crate::reorg::{self, Analysis, ExecReport};
use crate::system;
use fotocore::{tr, trn};

enum Phase {
    Idle,
    Analyzing { done: usize, total: usize },
    Analyzed(Analysis),
    Executing { done: usize, total: usize, current: String },
    Finished(ExecReport),
    Error(String),
}

struct ReorgWindow {
    folder: String,
    keep_event: bool,
    remove_empty: bool,
    phase: Arc<Mutex<Phase>>,
}

pub fn run() -> eframe::Result {
    let cfg = Config::load().unwrap_or_default();
    // Vorschlag: oberster fester Teil der Foto-Vorlage, z. B. D:\Fotos\Fuji XT5\Catalog
    let folder = cfg
        .photo_folder
        .split('\\')
        .take_while(|p| !p.contains('{') && !p.contains('['))
        .collect::<Vec<_>>()
        .join("\\");
    let options = eframe::NativeOptions {
        viewport: fotocore::ui_kit::hook_viewport(egui::ViewportBuilder::default()
            .with_title(fotocore::testmode::title(tr!("fotoSync – Ordner prüfen und umbenennen")))
            .with_inner_size([860.0, 620.0])
            .with_min_inner_size([560.0, 360.0])
            .with_icon(egui::IconData { rgba: crate::icon::rgba(None), width: crate::icon::SIZE, height: crate::icon::SIZE })),
        ..Default::default()
    };
    eframe::run_native(
        "fotoSync-reorg",
        options,
        Box::new(move |cc| {
            crate::style::apply(&cc.egui_ctx);
            Ok(Box::new(ReorgWindow { folder, keep_event: true, remove_empty: true, phase: Arc::new(Mutex::new(Phase::Idle)) }))
        }),
    )
}

impl ReorgWindow {
    fn start_analysis(&mut self, ctx: &egui::Context) {
        let root = PathBuf::from(self.folder.trim());
        let keep_event = self.keep_event;
        let phase = self.phase.clone();
        let ctx = ctx.clone();
        *phase.lock().unwrap() = Phase::Analyzing { done: 0, total: 0 };
        std::thread::spawn(move || {
            let res = Config::load().and_then(|cfg| {
                reorg::analyze(&root, &cfg, keep_event, |done, total| {
                    *phase.lock().unwrap() = Phase::Analyzing { done, total };
                    ctx.request_repaint();
                })
            });
            *phase.lock().unwrap() = match res {
                Ok(a) => Phase::Analyzed(a),
                Err(e) => Phase::Error(format!("{e:#}")),
            };
            ctx.request_repaint();
        });
    }

    fn start_execute(&mut self, ctx: &egui::Context, a: Analysis) {
        let phase = self.phase.clone();
        let ctx = ctx.clone();
        let remove_empty = self.remove_empty;
        let total = a.moves.len();
        *phase.lock().unwrap() = Phase::Executing { done: 0, total, current: String::new() };
        let a = Arc::new(a);
        std::thread::spawn(move || {
            let rep = reorg::execute(&a, remove_empty, |done, total, cur| {
                *phase.lock().unwrap() = Phase::Executing { done, total, current: cur.display().to_string() };
                ctx.request_repaint();
            });
            *phase.lock().unwrap() = Phase::Finished(rep);
            ctx.request_repaint();
        });
    }
}

impl eframe::App for ReorgWindow {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        crate::style::debug_shot(ui.ctx());
        let ctx = ui.ctx().clone();
        let busy = matches!(*self.phase.lock().unwrap(), Phase::Analyzing { .. } | Phase::Executing { .. });
        if busy {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(crate::style::BG).inner_margin(egui::Margin::same(16))).show(ui, |ui| {
            ui.label(tr!(
                "Prüft alle Fotos und Videos im Ordner (inkl. Unterordnern) gegen das aktuelle Namensschema aus den Einstellungen. \
                 Es wird erst nach Bestätigung etwas verändert."
            ));
            ui.add_space(4.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    ui.label(tr!("Ordner:"));
                    ui.add(egui::TextEdit::singleline(&mut self.folder).desired_width(ui.available_width() - 190.0));
                    if ui.button(tr!("Durchsuchen …")).clicked() {
                        let mut dlg = rfd::FileDialog::new().set_title(tr!("Ordner wählen"));
                        if std::path::Path::new(self.folder.trim()).is_dir() {
                            dlg = dlg.set_directory(self.folder.trim());
                        }
                        if let Some(p) = dlg.pick_folder() {
                            self.folder = p.display().to_string();
                            *self.phase.lock().unwrap() = Phase::Idle;
                        }
                    }
                    if ui.add(crate::style::primary(tr!("Prüfen"))).clicked() {
                        self.start_analysis(&ctx);
                    }
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.keep_event, tr!("Ereignisnamen aus bisherigem Ordner übernehmen"));
                    ui.checkbox(&mut self.remove_empty, tr!("Leere Ordner danach entfernen"));
                });
            });
            ui.separator();

            let mut run: Option<Analysis> = None;
            let mut phase = self.phase.lock().unwrap();
            match &mut *phase {
                Phase::Idle => {
                    ui.label(tr!("Ordner wählen und „Prüfen“ klicken."));
                }
                Phase::Analyzing { done, total } => {
                    ui.label(tr!("Lese Metadaten … {done} / {total}", done, total));
                    let f = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(f).show_percentage());
                }
                Phase::Analyzed(a) => {
                    ui.label(
                        RichText::new(trn!(
                            a.total,
                            "{n} Datei: {correct} korrekt, {moves} umzubenennen, {dups} Duplikate, {errors} Fehler",
                            "{n} Dateien: {correct} korrekt, {moves} umzubenennen, {dups} Duplikate, {errors} Fehler",
                            correct = a.correct,
                            moves = a.moves.len(),
                            dups = a.duplicates.len(),
                            errors = a.errors.len()
                        ))
                        .strong(),
                    );
                    if !a.moves.is_empty() {
                        ui.horizontal(|ui| {
                            if ui.button(RichText::new(trn!(a.moves.len(), "{n} Datei umbenennen / verschieben", "{n} Dateien umbenennen / verschieben")).strong()).clicked() {
                                run = Some(std::mem::take(a));
                            }
                            ui.small(tr!("Sidecars (.xmp, .dop, .pp3) werden mitgenommen."));
                        });
                    } else if a.errors.is_empty() {
                        ui.colored_label(crate::style::OK, tr!("Alles entspricht bereits dem Namensschema."));
                    }
                    if run.is_none() {
                        let root = a.root.clone();
                        let rel = move |p: &std::path::Path| p.strip_prefix(&root).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string());
                        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                            for e in &a.errors {
                                ui.colored_label(crate::style::ERR, e);
                            }
                            for (s, d) in &a.duplicates {
                                ui.colored_label(
                                    crate::style::WARN,
                                    tr!("Duplikat, bleibt: {file}  =  {other}", file = rel(s), other = d.display()),
                                );
                            }
                            for m in &a.moves {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(rel(&m.src)).monospace().small());
                                    ui.label("→");
                                    ui.label(RichText::new(m.dest.display().to_string()).monospace().small().strong());
                                    if !m.event.is_empty() {
                                        ui.small(tr!("(Ereignis „{event}“)", event = &m.event));
                                    }
                                });
                            }
                        });
                    }
                }
                Phase::Executing { done, total, current } => {
                    ui.label(tr!("Verschiebe {i} / {total}", i = (*done + 1).min(*total), total));
                    let f = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(f).show_percentage());
                    ui.small(current.as_str());
                }
                Phase::Finished(rep) => {
                    let ok = rep.errors.is_empty();
                    ui.label(
                        RichText::new(tr!(
                            "{files} Dateien und {sidecars} Sidecars verschoben, {dirs} leere Ordner entfernt.",
                            files = rep.moved,
                            sidecars = rep.sidecars,
                            dirs = rep.removed_dirs
                        ))
                        .strong()
                        .color(if ok { crate::style::OK } else { crate::style::WARN }),
                    );
                    ui.horizontal(|ui| {
                        ui.small(tr!("Protokoll: {path}", path = rep.log_file.display()));
                        if ui.small_button(tr!("Log-Ordner öffnen")).clicked() {
                            system::open_path(&crate::config::log_dir());
                        }
                    });
                    let lines: Vec<_> = rep.errors.iter().map(|e| (fotocore::ui_kit::Status::Error, e.to_string())).collect();
                    fotocore::ui_kit::log_lines(ui, "reorg-errors", &lines, f32::INFINITY);
                }
                Phase::Error(e) => {
                    ui.colored_label(crate::style::ERR, e.as_str());
                }
            }
            drop(phase);
            if let Some(a) = run {
                self.start_execute(&ctx, a);
            }
            ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                if ui.add_enabled(!busy, egui::Button::new(tr!("Schließen"))).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
    }
}
