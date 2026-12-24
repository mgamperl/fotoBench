//! Fenster: links die Sammlung, in der Mitte der Look zum Bearbeiten, rechts die Kamera.
//!
//! Alles mit der Kamera läuft in einem Hintergrund-Thread ([`App::start`]); er öffnet die
//! Verbindung, erledigt genau einen Auftrag und schließt sie wieder. Auf die Kamera
//! geschrieben wird nur über die Rückfrage [`Ask`] mit dem Vergleich alt/neu.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use eframe::egui::{self, Key, RichText};
use fotocore::fuji_look::{self, Collection, Profile, Recipe, WB_KELVIN};
use fotocore::help_window::{HelpWindow, Tab};
use fotocore::theme::{font, space};
use fotocore::{tr, trn, ui_kit};

use crate::camera::{self, Backup, Camera, Demo, Link, Report, Slot};
use crate::style as st;

const RECIPES_URL: &str = "https://fujirecipes.co/recipes";

pub fn run(look: Option<Recipe>) -> eframe::Result {
    let icon = egui::IconData { rgba: fotocore::appicon::rgba(fotocore::appicon::App::Sims, 64), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: ui_kit::hook_viewport(
            egui::ViewportBuilder::default()
                .with_title(fotocore::testmode::title("fujiSims"))
                .with_inner_size([1240.0, 800.0])
                .with_min_inner_size([860.0, 480.0])
                .with_icon(icon),
        ),
        ..Default::default()
    };
    eframe::run_native(
        "fujiSims",
        options,
        Box::new(move |cc| {
            st::apply(&cc.egui_ctx);
            let shots = std::env::var_os("FUJISIMS_SHOTS").map(PathBuf::from);
            let mut app = if shots.is_some() { App::demo() } else { App::new(look) };
            app.shots = shots.map(|dir| Shots { dir, step: 0, at: Instant::now(), taken: false });
            Ok(Box::new(app))
        }),
    )
}

/// Bearbeitungsstand eines Profils.
#[derive(Clone, Default)]
struct Editor {
    /// Fassung in der Sammlung (`None` = neu)
    saved: Option<Profile>,
    cur: Profile,
}

impl Editor {
    fn dirty(&self) -> bool {
        self.saved.as_ref() != Some(&self.cur)
    }
}

/// Wechsel, der auf „Änderungen speichern?“ wartet.
#[derive(Clone)]
enum Goto {
    Show(Box<Editor>),
    Quit,
}

/// Rückfrage vor dem Schreiben auf die Kamera.
struct Ask {
    recipe: Recipe,
    name: String,
    /// Zeitpunkt der Sicherung, die zurückgespielt wird
    restore: Option<String>,
    /// Warnung (z. B. Sicherung stammt von einem anderen Modell)
    warning: Option<String>,
    slot: Option<u16>,
}

enum Msg {
    Slot(u16),
    Read(Result<Camera>),
    Written(u16, Result<Report>),
}

struct Job {
    rx: mpsc::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    text: String,
    writing: bool,
}

struct Shots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

pub struct App {
    collection: Collection,
    loaded: Option<Option<SystemTime>>,
    checked: Option<Instant>,
    /// Nur vorführen: nichts speichern
    demo: bool,
    search: String,
    edit: Option<Editor>,
    pending: Option<Goto>,
    delete_ask: bool,
    paste: Option<String>,
    camera: Option<Camera>,
    job: Option<Job>,
    ask: Option<Ask>,
    backups: Option<Vec<Backup>>,
    /// Letzte Meldung: (Text, Farbe)
    message: Option<(String, egui::Color32)>,
    help: HelpWindow,
    quit: bool,
    shots: Option<Shots>,
}

impl App {
    fn empty() -> App {
        App {
            collection: Collection::default(),
            loaded: None,
            checked: None,
            demo: false,
            search: String::new(),
            edit: None,
            pending: None,
            delete_ask: false,
            paste: None,
            camera: None,
            job: None,
            ask: None,
            backups: None,
            message: None,
            help: HelpWindow::new(fotocore::help::Page::Sims),
            quit: false,
            shots: None,
        }
    }

    fn new(look: Option<Recipe>) -> App {
        let mut app = App::empty();
        app.reload();
        if let Some(r) = look {
            let known = app.collection.find_look(&r).cloned();
            app.edit = Some(match known {
                Some(p) => Editor { saved: Some(p.clone()), cur: p },
                None => Editor { saved: None, cur: Profile { recipe: r, ..Profile::default() } },
            });
        }
        app
    }

    /// Erfundene Sammlung und nachgebaute Kamera (Bildschirmfotos, Tests).
    fn demo() -> App {
        let street = Recipe { film: 0x11, grain: 4, chrome: 2, fx_blue: 1, wb_red: 2, wb_blue: -4, dr: 400, highlight: -15, color: 30, noise: -4, ..Recipe::default() };
        let mono = Recipe { film: 0x0E, grain: 5, mono_wc: 10, shadow: 20, ..Recipe::default() };
        let summer = Recipe { film: 0x13, wb: WB_KELVIN, kelvin: 5600, dr: 400, color: 20, ..Recipe::default() };
        let profile = |name: &str, recipe: &Recipe| Profile { name: name.into(), recipe: recipe.clone(), ..Profile::default() };
        let mut app = App::empty();
        app.demo = true;
        app.collection.profiles = vec![profile("Straße", &street), profile("Schwarzweiß kräftig", &mono), profile("Sommer am See", &summer)];
        app.edit = app.collection.profiles.first().map(|p| Editor { saved: Some(p.clone()), cur: p.clone() });
        app.camera = camera::read_all(&mut Demo::new(&[("Strasse", street), ("SW", mono), ("", Recipe::default()), ("Reise", Recipe { film: 0x14, dr_priority: 3, ..Recipe::default() })]), |_| true).ok();
        app
    }

    // ---- Sammlung ----

    /// Sammlung laden, wenn die Datei neu oder von fotoLib geändert ist.
    fn reload(&mut self) {
        if self.demo || self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.checked = Some(Instant::now());
        let mtime = std::fs::metadata(fuji_look::collection_path()).and_then(|m| m.modified()).ok();
        if self.loaded == Some(mtime) {
            return;
        }
        self.loaded = Some(mtime);
        match Collection::load() {
            Ok(c) => self.collection = c,
            Err(e) => self.fail(&e),
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Collection)) -> bool {
        if self.demo {
            f(&mut self.collection);
            return true;
        }
        match Collection::update(f) {
            Ok(c) => {
                self.collection = c;
                true
            }
            Err(e) => {
                self.fail(&e);
                false
            }
        }
    }

    fn fail(&mut self, e: &anyhow::Error) {
        log::warn!("{e:#}");
        self.message = Some((format!("{e:#}"), st::ERR));
    }

    fn save(&mut self) -> bool {
        let Some(e) = self.edit.clone() else { return true };
        let mut new = e.cur;
        new.name = new.name.trim().to_string();
        let stored = new.clone();
        let ok = self.change(move |c| match e.saved.and_then(|old| c.profiles.iter().position(|p| *p == old)) {
            Some(i) => c.profiles[i] = stored,
            // neu, oder inzwischen von fotoLib geändert: nichts überschreiben
            None => c.profiles.push(stored),
        });
        if ok {
            self.edit = Some(Editor { saved: Some(new.clone()), cur: new });
        }
        ok
    }

    /// Anderes Profil zeigen; ungespeicherte Änderungen erst erfragen.
    fn go(&mut self, to: Goto) {
        if self.edit.as_ref().is_some_and(Editor::dirty) {
            self.pending = Some(to);
        } else {
            self.arrive(to);
        }
    }

    fn arrive(&mut self, to: Goto) {
        match to {
            Goto::Show(e) => self.edit = Some(*e),
            Goto::Quit => self.quit = true,
        }
    }

    fn show_new(&mut self, cur: Profile) {
        self.go(Goto::Show(Box::new(Editor { saved: None, cur })));
    }

    // ---- Kamera ----

    fn start(&mut self, ctx: &egui::Context, text: String, writing: bool, work: impl FnOnce(&mut dyn Link, &mpsc::Sender<Msg>, &AtomicBool) -> Msg + Send + 'static, failed: impl FnOnce(anyhow::Error) -> Msg + Send + 'static) {
        if self.job.is_some() || self.demo {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, ctx) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let msg = match open_camera() {
                Ok(mut link) => work(link.as_mut(), &tx, &stop),
                Err(e) => failed(e),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
        self.message = None;
        self.job = Some(Job { rx, cancel, text, writing });
    }

    fn read_camera(&mut self, ctx: &egui::Context) {
        let repaint = ctx.clone();
        self.start(
            ctx,
            tr!("Verbindung zur Kamera …").to_string(),
            false,
            move |link, tx, stop| {
                Msg::Read(camera::read_all(link, |n| {
                    let _ = tx.send(Msg::Slot(n));
                    repaint.request_repaint();
                    !stop.load(Ordering::Relaxed)
                }))
            },
            |e| Msg::Read(Err(e)),
        );
    }

    /// Nach dem Auslesen: benannte Profile mit neuen Einstellungen gleich in die Sammlung, damit
    /// kein Look verloren geht, wenn sein Speicherplatz später überschrieben wird. Vorhandene
    /// Looks bleiben unberührt. Plätze ohne Namen (meist Werkseinstellungen) nur auf Knopfdruck:
    /// Sonst hießen alle Fotos mit Grundeinstellungen wie der Speicherplatz.
    fn collect(&mut self, cam: &Camera) {
        let (mut added, mut unnamed) = (Vec::new(), 0);
        let ok = self.change(|c| {
            for s in &cam.slots {
                let p = from_slot(&cam.model, s);
                if c.find_look(&p.recipe).is_some() {
                    continue;
                }
                if s.name.trim().is_empty() {
                    unnamed += 1;
                } else {
                    added.push(p.name.clone());
                    c.profiles.push(p);
                }
            }
        });
        if !ok {
            return; // Fehlermeldung steht schon da
        }
        let mut text = vec![trn!(cam.slots.len(), "{n} Profil gelesen", "{n} Profile gelesen").to_string()];
        if !added.is_empty() {
            text.push(tr!("Neu in der Sammlung: {names}", names = added.join(", ")).to_string());
        }
        if unnamed > 0 {
            text.push(trn!(unnamed, "{n} Profil ohne Namen nicht übernommen", "{n} Profile ohne Namen nicht übernommen").to_string());
        }
        self.message = Some((text.join(" · "), st::OK));
    }

    fn write_camera(&mut self, ctx: &egui::Context, ask: Ask, slot: Slot) {
        let n = slot.number;
        self.start(
            ctx,
            tr!("C{n} wird geschrieben – Kabel nicht abziehen", n).to_string(),
            true,
            move |link, _, _| {
                let model = link.model();
                let backup = |old: &Slot| {
                    let p = camera::save_backup(&camera::backup_dir(), &model, old)?;
                    log::info!("Sicherung {}", p.display());
                    Ok(())
                };
                Msg::Written(n, camera::write_slot(link, &slot, &ask.recipe, &ask.name, ask.restore.is_some(), backup))
            },
            move |e| Msg::Written(n, Err(e)),
        );
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else { return };
        ctx.request_repaint_after(Duration::from_millis(200));
        let done = loop {
            match job.rx.try_recv() {
                Ok(Msg::Slot(n)) => job.text = tr!("C{n} wird gelesen …", n).to_string(),
                Ok(m) => break Some(m),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => break None,
            }
        };
        self.job = None;
        match done {
            Some(Msg::Read(Ok(c))) => {
                self.collect(&c);
                self.camera = Some(c);
            }
            Some(Msg::Written(n, Ok(r))) => {
                self.message = Some(if r.problems.is_empty() {
                    (tr!("C{n} gespeichert und zurückgelesen: alles stimmt.", n).to_string(), st::OK)
                } else {
                    (tr!("C{n} gespeichert, aber die Kamera hat nicht alles übernommen: {list}", n, list = r.problems.join(", ")).to_string(), st::WARN)
                });
                if let Some(s) = self.camera.as_mut().and_then(|c| c.slots.iter_mut().find(|s| s.number == n)) {
                    *s = r.slot;
                }
            }
            Some(Msg::Read(Err(e))) => self.fail(&e),
            Some(Msg::Written(_, Err(e))) => {
                // Stand unklar: vor dem nächsten Schreiben neu lesen lassen
                self.camera = None;
                self.fail(&e);
            }
            _ => self.fail(&anyhow::anyhow!("{}", tr!("Verbindung zur Kamera gestört"))),
        }
    }

    // ---- Zeichnen ----

    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if fotocore::i18n::poll() {
            ctx.request_repaint();
        }
        // Änderungen von fotoLib bemerken, auch wenn sonst nichts passiert
        ctx.request_repaint_after(Duration::from_secs(3));
        self.reload();
        self.poll(&ctx);
        ui_kit::test_mode_banner(ui);
        egui::Panel::top("oben").frame(st::panel()).show(ui, |ui| self.top_bar(ui));
        egui::Panel::left("sammlung").frame(st::panel()).resizable(true).default_size(280.0).min_size(200.0).show(ui, |ui| self.list(ui));
        egui::Panel::right("kamera").frame(st::panel()).resizable(true).default_size(360.0).min_size(260.0).show(ui, |ui| self.camera_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| self.editor(ui));
        self.paste_dialog(&ctx);
        self.save_dialog(&ctx);
        self.delete_dialog(&ctx);
        self.ask_dialog(&ctx);
        self.backup_dialog(&ctx);
        self.help.show(&ctx, &[], &["fujiSims"]);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.add(st::primary(tr!("Rezept einfügen …"))).on_hover_text(tr!("Text eines Rezepts von einer Webseite übernehmen")).clicked() {
                self.paste = Some(String::new());
            }
            if ui.button(tr!("Neues Profil")).on_hover_text(tr!("Leeres Profil mit den Grundeinstellungen anlegen")).clicked() {
                self.show_new(Profile::default());
            }
            if ui.button(tr!("Rezepte im Browser")).on_hover_text(tr!("fujirecipes.co öffnen. Dort ein Rezept markieren, kopieren und hier mit „Rezept einfügen“ übernehmen.")).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(RECIPES_URL));
            }
            if ui.button(tr!("Hilfe")).clicked() || ui.input(|i| i.key_pressed(Key::F1)) {
                self.help.open_tab(Tab::Manual);
            }
        });
        if let Some((text, color)) = self.message.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(text).color(color));
                if ui.small_button(tr!("Schließen")).clicked() {
                    self.message = None;
                }
            });
        }
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        ui.label(st::heading(tr!("Meine Looks")));
        ui.add(ui_kit::text_field(&mut self.search).hint_text(tr!("Suchen")).desired_width(f32::INFINITY));
        let q = self.search.trim().to_lowercase();
        let mut open = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if self.collection.profiles.is_empty() {
                ui.add(egui::Label::new(st::small(tr!("Noch leer. Rezept einfügen, Profile aus der Kamera übernehmen oder in fotoLib einem Look einen Namen geben."))).wrap());
            }
            for (i, (film, looks)) in film_groups(&self.collection.profiles, &q).into_iter().enumerate() {
                if i > 0 {
                    ui.add_space(space::M);
                }
                ui.add(egui::Label::new(st::small(fuji_look::film_name(film)).strong()).truncate());
                // Linksbündig und in voller Breite, dicht unter der Überschrift des Films
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = space::XS;
                    for p in looks {
                        let selected = self.edit.as_ref().is_some_and(|e| e.saved.as_ref() == Some(p));
                        let name = if p.name.is_empty() { tr!("ohne Namen") } else { p.name.as_str() };
                        let mut hint = p.recipe.short();
                        if !p.slot.is_empty() {
                            hint = format!("{}\n{hint}", p.slot);
                        }
                        if ui.add(egui::Button::selectable(selected, name).truncate()).on_hover_text(hint).clicked() && !selected {
                            open = Some(p.clone());
                        }
                    }
                });
            }
        });
        if let Some(p) = open {
            self.go(Goto::Show(Box::new(Editor { saved: Some(p.clone()), cur: p })));
        }
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        let Some(e) = &mut self.edit else {
            ui.centered_and_justified(|ui| ui.label(RichText::new(tr!("Links einen Look wählen oder ein Rezept einfügen")).color(st::MUTED)));
            return;
        };
        let (mut save, mut revert, mut send, mut copy, mut delete) = (false, false, false, false, false);
        let dirty = e.dirty();
        ui.horizontal(|ui| {
            ui.label(tr!("Name"));
            ui.add(ui_kit::text_field(&mut e.cur.name).hint_text(tr!("z. B. Straße")).desired_width(ui.available_width()));
        });
        ui.horizontal_wrapped(|ui| {
            save = ui.add_enabled(dirty && !e.cur.name.trim().is_empty(), st::primary(tr!("Speichern"))).on_disabled_hover_text(tr!("Nichts geändert oder noch kein Name")).clicked();
            revert = e.saved.is_some() && ui.add_enabled(dirty, egui::Button::new(tr!("Zurücksetzen"))).on_hover_text(tr!("Änderungen seit dem letzten Speichern verwerfen")).clicked();
            send = ui.add_enabled(self.job.is_none(), egui::Button::new(tr!("Auf die Kamera …"))).on_hover_text(tr!("Diesen Look auf einen Speicherplatz C1–C7 schreiben (mit Vergleich und Rückfrage)")).clicked();
            if e.saved.is_some() {
                copy = ui.button(tr!("Duplizieren")).clicked();
                delete = ui.button(tr!("Löschen …")).clicked();
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("regler").num_columns(2).spacing([space::L, space::S]).show(ui, |ui| recipe_editor(ui, &mut e.cur.recipe));
            ui.add_space(space::M);
            ui.label(tr!("Notiz"));
            ui.add(ui_kit::text_area(&mut e.cur.note).desired_rows(3).desired_width(f32::INFINITY).hint_text(tr!("Quelle, empfohlene ISO, Belichtungskorrektur …")));
            if !e.cur.slot.is_empty() {
                ui.label(st::small(tr!("Gelesen aus {slot}", slot = e.cur.slot.as_str())));
            }
        });
        if revert && let Some(p) = &e.saved {
            e.cur = p.clone();
        }
        if copy {
            let cur = Profile { name: tr!("{name} (Kopie)", name = e.cur.name.as_str()).to_string(), ..e.cur.clone() };
            self.show_new(cur);
        } else if send {
            let (recipe, name) = (e.cur.recipe.clone(), camera::camera_name(&e.cur.name));
            self.ask_write(recipe, name, None, None);
        } else if save {
            self.save();
        }
        self.delete_ask |= delete;
    }

    fn ask_write(&mut self, recipe: Recipe, name: String, restore: Option<(String, u16)>, warning: Option<String>) {
        self.message = None;
        if self.camera.is_none() {
            self.message = Some((tr!("Zuerst rechts die Profile aus der Kamera lesen.").to_string(), st::WARN));
            return;
        }
        if let Err(e) = camera::validate(&recipe) {
            self.fail(&e);
            return;
        }
        let slot = restore.as_ref().map(|r| r.1);
        self.ask = Some(Ask { recipe, name, restore: restore.map(|r| r.0), warning, slot });
    }

    fn camera_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(st::heading(tr!("Kamera")));
        let ctx = ui.ctx().clone();
        if let Some(job) = &self.job {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(&job.text);
                if !job.writing && ui.button(tr!("Abbrechen")).clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            });
        } else {
            let (mut read, mut backups) = (false, false);
            ui.horizontal_wrapped(|ui| {
                read = ui
                    .add_enabled(cfg!(windows), egui::Button::new(tr!("Profile lesen")))
                    .on_hover_text(tr!("Liest C1–C7 aus der angeschlossenen Kamera, ändert dort nichts. Neue Looks mit Namen kommen gleich in die Sammlung."))
                    .on_disabled_hover_text(tr!("Die Verbindung zur Kamera gibt es derzeit nur unter Windows"))
                    .clicked();
                backups = ui.button(tr!("Sicherungen …")).on_hover_text(tr!("Vor jedem Schreiben gesicherte Speicherplätze ansehen und zurückspielen")).clicked();
            });
            if read {
                self.read_camera(&ctx);
            }
            if backups {
                self.backups = Some(if self.demo { Vec::new() } else { camera::list_backups(&camera::backup_dir()) });
            }
        }
        let Some(cam) = &self.camera else {
            ui.add(egui::Label::new(st::small(tr!("Kamera einschalten, im Menü den USB-Verbindungsmodus „USB RAW-KONV./BACKUP-WIEDERH.“ wählen, mit einem Datenkabel anschließen und dann „Profile lesen“."))).wrap());
            return;
        };
        ui.label(RichText::new(&cam.model).color(st::MUTED));
        let mut take = None;
        let mut take_all = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            take_all = ui.button(tr!("Alle in die Sammlung")).on_hover_text(tr!("Übernimmt jedes Profil, dessen Einstellungen in der Sammlung noch fehlen")).clicked();
            for s in &cam.slots {
                st::card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(slot_title(s)).strong().color(st::TEXT));
                    ui.add(egui::Label::new(st::small(s.recipe.short())).wrap());
                    match self.collection.find_look(&s.recipe) {
                        Some(p) => {
                            ui.label(st::small(tr!("In der Sammlung: {name}", name = p.name.as_str())));
                        }
                        None => {
                            if ui.small_button(tr!("In die Sammlung")).clicked() {
                                take = Some(from_slot(&cam.model, s));
                            }
                        }
                    }
                });
            }
        });
        if take_all {
            let all: Vec<Profile> = cam.slots.iter().map(|s| from_slot(&cam.model, s)).collect();
            let mut added = 0;
            let ok = self.change(|c| {
                for p in all {
                    if c.find_look(&p.recipe).is_none() {
                        c.profiles.push(p);
                        added += 1;
                    }
                }
            });
            if ok {
                self.message = Some((trn!(added, "{n} Profil übernommen", "{n} Profile übernommen").to_string(), st::OK));
            }
        } else if let Some(p) = take {
            self.change(|c| c.profiles.push(p));
        }
    }

    // ---- Dialoge ----

    fn paste_dialog(&mut self, ctx: &egui::Context) {
        let Some(text) = &mut self.paste else { return };
        let (mut take, mut close) = (None, false);
        ui_kit::dialog_sized(ctx, "rezept", egui::vec2(620.0, 560.0), |ui| {
            ui.label(st::heading(tr!("Rezept einfügen")));
            ui.add(egui::Label::new(st::small(tr!("Das Rezept auf der Webseite markieren, kopieren (Strg+C) und hier einfügen (Strg+V). Auch die ganze Seite geht."))).wrap());
            egui::ScrollArea::vertical().id_salt("text").max_height(200.0).show(ui, |ui| {
                ui.add(ui_kit::text_area(text).desired_rows(9).desired_width(f32::INFINITY).hint_text("Film Simulation: Classic Negative …"));
            });
            let parsed = fuji_look::parse_text(text);
            ui.separator();
            match &parsed {
                Some(p) => {
                    ui.label(RichText::new(trn!(p.found, "{n} Einstellung erkannt", "{n} Einstellungen erkannt")).color(st::OK));
                    egui::ScrollArea::vertical().id_salt("erkannt").max_height(200.0).show(ui, |ui| rows_grid(ui, &p.recipe));
                }
                None if text.trim().is_empty() => {}
                None => {
                    ui.label(RichText::new(tr!("Darin ist kein Rezept zu erkennen – es braucht mindestens die Filmsimulation und ein paar Werte.")).color(st::WARN));
                }
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(parsed.is_some(), st::primary(tr!("Übernehmen"))).on_hover_text(tr!("Als neues Profil öffnen; gespeichert wird erst danach")).clicked() {
                    take = parsed;
                }
                close = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if let Some(p) = take {
            self.paste = None;
            self.show_new(Profile { recipe: p.recipe, note: p.note, ..Profile::default() });
        } else if close {
            self.paste = None;
        }
    }

    fn save_dialog(&mut self, ctx: &egui::Context) {
        if self.pending.is_none() {
            return;
        }
        let named = self.edit.as_ref().is_some_and(|e| !e.cur.name.trim().is_empty());
        let (mut save, mut drop, mut cancel) = (false, false, false);
        ui_kit::dialog(ctx, "ungespeichert", 420.0, false, |ui| {
            ui.label(st::heading(tr!("Änderungen speichern?")));
            ui.label(tr!("Der Look ist noch nicht in der Sammlung gespeichert."));
            ui.horizontal(|ui| {
                save = ui.add_enabled(named, st::primary(tr!("Speichern"))).on_disabled_hover_text(tr!("Der Look braucht erst einen Namen")).clicked();
                drop = ui.button(tr!("Verwerfen")).clicked();
                cancel = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if cancel {
            self.pending = None;
        } else if (drop || save && self.save())
            && let Some(to) = self.pending.take()
        {
            self.edit = None;
            self.arrive(to);
        } else if save {
            self.pending = None;
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.edit.as_ref().and_then(|e| e.saved.clone()).filter(|_| self.delete_ask) else {
            self.delete_ask = false;
            return;
        };
        let (mut yes, mut no) = (false, false);
        ui_kit::dialog(ctx, "loeschen", 420.0, false, |ui| {
            ui.label(st::heading(tr!("Look löschen?")));
            ui.add(egui::Label::new(tr!("„{name}“ verschwindet endgültig aus der Sammlung. Fotos und Kamera bleiben unverändert.", name = p.name.as_str())).wrap());
            ui.horizontal(|ui| {
                yes = ui.button(RichText::new(tr!("Löschen")).color(st::ERR)).clicked();
                no = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if yes {
            let gone = self.change(|c| {
                if let Some(i) = c.profiles.iter().position(|x| *x == p) {
                    c.profiles.remove(i);
                }
            });
            if gone {
                self.edit = None;
            }
        }
        if yes || no {
            self.delete_ask = false;
        }
    }

    fn ask_dialog(&mut self, ctx: &egui::Context) {
        let (Some(ask), Some(cam)) = (&mut self.ask, &self.camera) else { return };
        let (mut go, mut close) = (false, false);
        ui_kit::dialog_sized(ctx, "schreiben", egui::vec2(600.0, 560.0), |ui| {
            ui.label(st::heading(tr!("Auf die Kamera speichern")));
            if let Some(when) = &ask.restore {
                ui.label(tr!("Sicherung vom {when}", when = when.as_str()));
            }
            if let Some(w) = &ask.warning {
                ui.add(egui::Label::new(RichText::new(w).color(st::WARN)).wrap());
            }
            ui.label(tr!("Welcher Speicherplatz soll überschrieben werden?"));
            ui.horizontal_wrapped(|ui| {
                for s in &cam.slots {
                    if ui.add(egui::Button::selectable(ask.slot == Some(s.number), slot_title(s))).clicked() {
                        ask.slot = Some(s.number);
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(tr!("Name in der Kamera"));
                ui.add(ui_kit::text_field(&mut ask.name).char_limit(camera::NAME_MAX).desired_width(260.0)).on_hover_text(tr!("Höchstens 25 Zeichen, ohne Umlaute. Leer = vorhandenen Namen behalten."));
            });
            let slot = cam.slots.iter().find(|s| Some(s.number) == ask.slot);
            egui::ScrollArea::vertical().max_height((ui.available_height() - 90.0).max(80.0)).show(ui, |ui| {
                let Some(s) = slot else { return };
                let name = camera::camera_name(&ask.name);
                let mut diff = s.recipe.diff(&ask.recipe);
                if name != s.name && (!name.is_empty() || ask.restore.is_some()) {
                    diff.insert(0, (tr!("Name"), s.name.clone(), name));
                }
                if diff.is_empty() {
                    ui.label(tr!("Dort steht schon genau dieser Look."));
                    return;
                }
                egui::Grid::new("vergleich").num_columns(3).striped(true).spacing([space::L, space::XS]).show(ui, |ui| {
                    ui.label("");
                    ui.label(st::small(tr!("bisher")));
                    ui.label(st::small(tr!("neu")));
                    ui.end_row();
                    for (what, old, new) in diff {
                        ui.label(what);
                        ui.label(RichText::new(old).color(st::MUTED));
                        ui.label(RichText::new(new).strong());
                        ui.end_row();
                    }
                });
            });
            ui.add(egui::Label::new(st::small(tr!("Der bisherige Stand wird vorher gesichert und lässt sich über „Sicherungen“ zurückspielen. Fujifilm dokumentiert diesen Weg nicht; er beruht auf Erkenntnissen anderer Projekte."))).wrap());
            ui.horizontal(|ui| {
                let text = ask.slot.map_or(tr!("Überschreiben").to_string(), |n| tr!("C{n} überschreiben", n).to_string());
                go = ui.add_enabled(slot.is_some() && self.job.is_none(), st::primary(&text)).clicked();
                close = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if go {
            let slot = cam.slots.iter().find(|s| Some(s.number) == ask.slot).cloned();
            if let (Some(a), Some(s)) = (self.ask.take(), slot) {
                self.write_camera(ctx, a, s);
            }
        } else if close {
            self.ask = None;
        }
    }

    fn backup_dialog(&mut self, ctx: &egui::Context) {
        let Some(list) = &self.backups else { return };
        let (mut restore, mut take, mut close) = (None, None, false);
        ui_kit::dialog_sized(ctx, "sicherungen", egui::vec2(640.0, 520.0), |ui| {
            ui.label(st::heading(tr!("Sicherungen")));
            ui.add(egui::Label::new(st::small(tr!("Vor jedem Schreiben wird der alte Inhalt des Speicherplatzes gesichert."))).wrap());
            egui::ScrollArea::vertical().auto_shrink([false, false]).max_height((ui.available_height() - 48.0).max(80.0)).show(ui, |ui| {
                if list.is_empty() {
                    ui.label(RichText::new(tr!("Noch keine Sicherungen")).color(st::MUTED));
                }
                for b in list {
                    st::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(format!("{} · {} · C{} {}", b.when, b.camera, b.slot, b.name)).strong());
                        ui.add(egui::Label::new(st::small(b.recipe().short())).wrap());
                        ui.horizontal(|ui| {
                            if ui.small_button(tr!("Zurückspielen …")).on_hover_text(tr!("Mit Vergleich und Rückfrage auf die Kamera schreiben")).clicked() {
                                restore = Some(b.clone());
                            }
                            if ui.small_button(tr!("In die Sammlung")).clicked() {
                                take = Some(Profile { name: b.name.clone(), recipe: b.recipe().normalized(), slot: format!("{} C{}", b.camera, b.slot), note: String::new() });
                            }
                        });
                    });
                }
            });
            close = ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
        });
        if let Some(b) = restore {
            self.backups = None;
            let other = self.camera.as_ref().is_some_and(|c| c.model != b.camera);
            let warning = other.then(|| tr!("Diese Sicherung stammt von einer anderen Kamera ({camera}).", camera = b.camera.as_str()).to_string());
            self.ask_write(b.recipe(), b.name.clone(), Some((b.when.clone(), b.slot)), warning);
        } else if let Some(p) = take {
            self.backups = None;
            self.show_new(p);
        } else if close {
            self.backups = None;
        }
    }

    /// Screenshot-Hook `FUJISIMS_SHOTS` (siehe Programm-Doku): je Schritt ein Bild.
    fn run_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 4] = ["haupt", "einfuegen", "schreiben", "sicherungen"];
        let Some(s) = &mut self.shots else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let (step, wait) = (s.step, s.at.elapsed());
        if wait > Duration::from_millis(1500) && !s.taken {
            s.taken = true;
            let path = s.dir.join(format!("{}.png", NAMES[step.min(3)]));
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        }
        if wait > Duration::from_millis(2500) {
            (s.step, s.at, s.taken) = (step + 1, Instant::now(), false);
            self.shot_state(step + 1);
        }
    }

    fn shot_state(&mut self, step: usize) {
        (self.paste, self.ask, self.backups) = (None, None, None);
        match step {
            1 => self.paste = Some("Film Simulation: Classic Chrome\nDynamic Range: DR400\nWhite Balance: Daylight, +2 Red & -4 Blue\nHighlight: -1\nShadow: +1\nColor: +2".into()),
            2 => {
                if let Some(p) = self.collection.profiles.first().cloned() {
                    self.ask_write(p.recipe, camera::camera_name(&p.name), None, None);
                    if let Some(a) = &mut self.ask {
                        a.slot = Some(4);
                    }
                }
            }
            3 => self.backups = Some(Vec::new()),
            _ => self.quit = true,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        fotocore::os::set_taskbar_icon_once();
        let ctx = ui.ctx().clone();
        self.draw(ui);
        self.run_shots(&ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit && !self.demo {
            if self.job.as_ref().is_some_and(|j| j.writing) {
                // Halb geschriebene Profile vermeiden
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.message = Some((tr!("Bitte warten, bis das Profil fertig geschrieben ist.").to_string(), st::WARN));
            } else if self.edit.as_ref().is_some_and(Editor::dirty) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.pending = Some(Goto::Quit);
            }
        } else if self.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn open_camera() -> Result<Box<dyn Link>> {
    #[cfg(windows)]
    {
        Ok(Box::new(crate::wpd::open()?))
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("{}", tr!("Die Verbindung zur Kamera gibt es derzeit nur unter Windows"))
    }
}

fn slot_title(s: &Slot) -> String {
    if s.name.is_empty() { format!("C{}", s.number) } else { format!("C{} · {}", s.number, s.name) }
}

/// Profil der Sammlung aus einem Speicherplatz.
fn from_slot(model: &str, s: &Slot) -> Profile {
    let name = if s.name.is_empty() { format!("{model} C{}", s.number) } else { s.name.clone() };
    // Nicht `normalized`: auch die von der Priorität Dynamikbereich verdeckten Werte behalten
    Profile { name, recipe: s.recipe.clone(), slot: format!("{model} C{}", s.number), note: String::new() }
}

fn rows_grid(ui: &mut egui::Ui, r: &Recipe) {
    egui::Grid::new("werte").num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
        for (k, v) in r.rows() {
            ui.label(RichText::new(k).color(st::MUTED));
            ui.label(v);
            ui.end_row();
        }
    });
}

/// Auswahlliste in einer Rasterzeile.
/// Looks der Liste nach Filmsimulation (Reihenfolge wie [`fuji_look::FILMS`]), darin nach
/// Namen. `q` ist der kleingeschriebene Suchtext.
fn film_groups<'a>(profiles: &'a [Profile], q: &str) -> Vec<(u16, Vec<&'a Profile>)> {
    let hit = |p: &&Profile| q.is_empty() || [&p.name, &p.recipe.short(), &p.note].iter().any(|t| t.to_lowercase().contains(q));
    let mut groups: Vec<(u16, Vec<&Profile>)> = Vec::new();
    for p in profiles.iter().filter(hit) {
        match groups.iter_mut().find(|g| g.0 == p.recipe.film) {
            Some(g) => g.1.push(p),
            None => groups.push((p.recipe.film, vec![p])),
        }
    }
    groups.sort_by_key(|g| fuji_look::FILMS.iter().position(|f| f.0 == g.0).unwrap_or(usize::MAX));
    for g in &mut groups {
        g.1.sort_by_key(|p| p.name.to_lowercase());
    }
    groups
}

fn choice<T: PartialEq + Copy>(ui: &mut egui::Ui, label: &str, value: &mut T, items: &[(T, String)]) {
    ui.label(label);
    let shown = items.iter().find(|i| i.0 == *value).map_or("?", |i| i.1.as_str());
    egui::ComboBox::from_id_salt(label).width(220.0).height(420.0).selected_text(shown).show_ui(ui, |ui| {
        for (v, text) in items {
            ui.selectable_value(value, *v, text);
        }
    });
    ui.end_row();
}

/// Regler in Schritten, wie ihn das Kameramenü hat. `value` und Grenzen in Zehnteln.
fn slider(ui: &mut egui::Ui, label: &str, value: &mut i16, lo: i16, hi: i16, step: i16) {
    ui.label(label);
    let mut v = f64::from(*value) / 10.0;
    let s = egui::Slider::new(&mut v, f64::from(lo) / 10.0..=f64::from(hi) / 10.0)
        .step_by(f64::from(step) / 10.0)
        .custom_formatter(|v, _| fuji_look::dial((v * 10.0).round() as i16))
        .custom_parser(|t| t.trim().replace(',', ".").parse().ok());
    if ui.add(s).changed() {
        *value = (v * 10.0).round() as i16;
    }
    ui.end_row();
}

/// Alle Bildeinstellungen; wirkungslose fehlen (wie im Kameramenü ausgegraut).
fn recipe_editor(ui: &mut egui::Ui, r: &mut Recipe) {
    let films: Vec<(u16, String)> = fuji_look::FILMS.iter().map(|f| (f.0, f.1.to_string())).collect();
    choice(ui, tr!("Filmsimulation"), &mut r.film, &films);
    let mono = fuji_look::is_mono(r.film);
    if mono && r.film != 0x0A {
        slider(ui, tr!("Warm/kalt"), &mut r.mono_wc, -180, 180, 10);
        slider(ui, tr!("Magenta/grün"), &mut r.mono_mg, -180, 180, 10);
    }
    let mut levels = vec![0, 3, 1, 2];
    if r.dr_priority == fuji_look::DR_PRIORITY_ON {
        levels.push(r.dr_priority);
    }
    let levels: Vec<(u8, String)> = levels.into_iter().map(|p| (p, fuji_look::dr_priority_name(p).to_string())).collect();
    choice(ui, tr!("Priorität Dynamikbereich"), &mut r.dr_priority, &levels);
    if r.dr_priority == 0 {
        let auto = tr!("Automatik").to_string();
        choice(ui, tr!("Dynamikbereich"), &mut r.dr, &[(0, auto), (100, "DR100".into()), (200, "DR200".into()), (400, "DR400".into())]);
    }
    choice(ui, tr!("Körnung"), &mut r.grain, &[1, 2, 3, 4, 5].map(|g| (g, fuji_look::grain_name(g).to_string())));
    let levels = [0, 1, 2].map(|l| (l, fuji_look::level_name(l).to_string()));
    if !mono {
        choice(ui, tr!("Farbe Chrom"), &mut r.chrome, &levels);
        choice(ui, tr!("Farbe Chrom FX Blau"), &mut r.fx_blue, &levels);
    }
    choice(ui, tr!("Haut glätten"), &mut r.smooth_skin, &levels);
    let wbs: Vec<(u16, String)> = fuji_look::WHITE_BALANCES.iter().map(|w| (w.0, fuji_look::wb_name(w.0))).collect();
    choice(ui, tr!("Weißabgleich"), &mut r.wb, &wbs);
    if r.wb == WB_KELVIN {
        if r.kelvin == 0 {
            r.kelvin = 5500;
        }
        ui.label(tr!("Farbtemperatur"));
        ui.add(egui::Slider::new(&mut r.kelvin, 2500..=10000).step_by(10.0).suffix(" K"));
        ui.end_row();
    }
    for (label, v) in [(tr!("WB-Verschiebung Rot"), &mut r.wb_red), (tr!("WB-Verschiebung Blau"), &mut r.wb_blue)] {
        ui.label(label);
        ui.add(egui::Slider::new(v, -9..=9).custom_formatter(|v, _| format!("{v:+.0}")));
        ui.end_row();
    }
    if r.dr_priority == 0 {
        slider(ui, tr!("Lichter"), &mut r.highlight, -20, 40, 5);
        slider(ui, tr!("Schatten (Tonwert)"), &mut r.shadow, -20, 40, 5);
    }
    if !mono {
        slider(ui, tr!("Farbe (Sättigung)"), &mut r.color, -40, 40, 10);
    }
    slider(ui, tr!("Schärfe"), &mut r.sharpness, -40, 40, 10);
    let mut noise = i16::from(r.noise) * 10;
    slider(ui, tr!("Rauschreduzierung"), &mut noise, -40, 40, 10);
    r.noise = (noise / 10) as i8;
    slider(ui, tr!("Klarheit"), &mut r.clarity, -50, 50, 10);
    ui.label("");
    ui.add(egui::Label::new(RichText::new(tr!("Klarheit ungleich 0 macht das Speichern in der Kamera langsamer.")).size(font::SMALL).color(st::MUTED)).wrap());
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(app: &mut App) {
        let ctx = egui::Context::default();
        st::apply(&ctx);
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1240.0, 800.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            assert!(!out.shapes.is_empty());
            out.textures_delta.clear();
        }
    }

    #[test]
    fn looks_are_grouped_by_film() {
        let look = |name: &str, film| Profile { name: name.into(), recipe: Recipe { film, ..Recipe::default() }, ..Profile::default() };
        let all = [look("Strand", 0x15), look("stadt", 0x0B), look("Abend", 0x11), look("Berge", 0x0B)];
        let names = |q: &str| film_groups(&all, q).into_iter().map(|(f, v)| (f, v.iter().map(|p| p.name.clone()).collect::<Vec<_>>().join(","))).collect::<Vec<_>>();
        assert_eq!(names(""), [(0x0B, "Berge,stadt".to_string()), (0x11, "Abend".into()), (0x15, "Strand".into())]);
        assert_eq!(names("st"), [(0x0B, "stadt".to_string()), (0x15, "Strand".into())]);
        assert_eq!(names("classic chrome"), [(0x0B, "Berge,stadt".to_string())]);
        assert!(names("xyz").is_empty());
    }

    /// Strg+V im Fenster „Rezept einfügen“: Der Text kommt an und wird erkannt.
    #[test]
    fn pasted_recipe_is_recognized() {
        let mut app = App::demo();
        app.paste = Some(String::new());
        let ctx = egui::Context::default();
        st::apply(&ctx);
        let mut field = None;
        for step in 0..8 {
            let mut events = Vec::new();
            if let (1..=3, Some(pos)) = (step, field) {
                events.push(egui::Event::PointerMoved(pos));
                if step > 1 {
                    events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: step == 2, modifiers: Default::default() });
                }
            }
            if step == 5 {
                events.push(egui::Event::Paste("Film Simulation: Classic Chrome\nDynamic Range: DR400\nHighlight: -1\nShadow: +1".into()));
            }
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1240.0, 800.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            // Mitte des Textfelds: der Hinweistext steht oben links darin
            field = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with("Film Simulation: Classic Negative") => Some(t.pos + egui::vec2(20.0, 8.0)),
                _ => None,
            }).or(field);
            out.textures_delta.clear();
        }
        let text = app.paste.clone().unwrap();
        assert!(text.starts_with("Film Simulation: Classic Chrome"), "{text:?}");
        assert_eq!(fuji_look::parse_text(&text).unwrap().recipe.dr, 400);
    }

    /// Alle Ansichten und Dialoge zeichnen, auch ohne Kamera und Auswahl.
    #[test]
    fn draws_every_state() {
        let mut app = App::demo();
        let before = app.collection.clone();
        for step in 0..=3 {
            app.shot_state(step);
            app.quit = false;
            frame(&mut app);
        }
        for p in before.profiles.clone() {
            app.go(Goto::Show(Box::new(Editor { saved: Some(p.clone()), cur: p })));
            frame(&mut app);
        }
        app.delete_ask = true;
        frame(&mut app);
        assert_eq!(app.collection, before, "Zeichnen ändert nichts");
        assert!(!app.edit.as_ref().unwrap().dirty());
        let mut none = App::demo();
        (none.edit, none.camera) = (None, None);
        none.collection = Collection::default();
        frame(&mut none);
    }

    #[test]
    fn unsaved_changes_are_kept_until_answered() {
        let mut app = App::demo();
        app.edit.as_mut().unwrap().cur.recipe.color = 10;
        app.show_new(Profile::default());
        assert!(app.pending.is_some());
        frame(&mut app);
        assert_eq!(app.edit.as_ref().unwrap().cur.recipe.color, 10);
        assert!(app.save());
        assert_eq!(app.collection.profiles[0].recipe.color, 10);
        assert_eq!(app.collection.profiles.len(), 3, "vorhandenes Profil geändert, keines dazu");
        // fotoLib hat das Profil inzwischen umbenannt: beide bleiben erhalten
        app.collection.profiles[0].name = "Umbenannt".into();
        app.edit.as_mut().unwrap().cur.recipe.color = 20;
        assert!(app.save());
        assert_eq!(app.collection.profiles.len(), 4);
    }

    /// Kamera auslesen: Neues kommt dazu, Vorhandenes bleibt – auch wenn sein Platz inzwischen
    /// überschrieben, umbenannt oder leer ist.
    #[test]
    fn reading_the_camera_keeps_old_looks_and_adds_new() {
        let read = |slots: &[(&str, Recipe)]| camera::read_all(&mut Demo::new(slots), |_| true).unwrap();
        let old = Recipe { film: 0x11, color: 20, highlight: -15, ..Recipe::default() };
        let new = Recipe { film: 0x13, color: 10, ..Recipe::default() };
        let mut app = App::demo();
        app.collection = Collection::default();
        app.collect(&read(&[("Sommer", old.clone()), ("", Recipe::default())]));
        assert_eq!(app.collection.profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Sommer"], "ohne Namen nicht");
        // Alle Einstellungen gespeichert, auch zum Zurückschreiben
        assert_eq!(app.collection.profiles[0].recipe, old);
        app.collection.profiles[0].note = "ISO 800".into();
        let first = app.collection.profiles[0].clone();
        // Platz überschrieben, dazu gleicher Name mit anderen Einstellungen
        app.collect(&read(&[("Abend", new.clone()), ("Sommer", Recipe { color: 40, ..old.clone() })]));
        assert_eq!(app.collection.profiles.len(), 3);
        assert_eq!(app.collection.profiles[0], first);
        // In der Kamera nur umbenannt, und derselbe Look auf zwei Plätzen: nichts Neues
        let before = app.collection.clone();
        app.collect(&read(&[("Anders", old.clone()), ("Nochmal", old)]));
        assert_eq!(app.collection, before);
        // Neuer Look auf zwei Plätzen: einmal
        let twice = Recipe { film: 0x0B, ..Recipe::default() };
        app.collect(&read(&[("Nacht", twice.clone()), ("Nacht", twice)]));
        assert_eq!(app.collection.profiles.len(), 4);
    }

    #[test]
    fn writing_needs_a_read_camera_and_a_valid_recipe() {
        let mut app = App::demo();
        let r = app.collection.profiles[0].recipe.clone();
        app.ask_write(Recipe { film: 0x99, ..r.clone() }, "x".into(), None, None);
        assert!(app.ask.is_none() && app.message.is_some());
        app.camera = None;
        app.ask_write(r, "x".into(), None, None);
        assert!(app.ask.is_none() && app.message.is_some());
    }
}
