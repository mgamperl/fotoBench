//! Fuji-Looks in fotoLib: Abschnitt „FUJI-LOOK“ in der Info-Spalte (Name aus der Sammlung oder
//! das ähnlichste Profil, alle Bildeinstellungen), Dialog „Look benennen“, Suche nach Fotos mit
//! demselben Look und Start von fujiSims (Sammlung bearbeiten, Profile mit der Kamera tauschen).
//!
//! Die Sammlung (`looks.json`, [`fotocore::fuji_look`]) ändern beide Programme; fotoLib sieht
//! alle zwei Sekunden nach und überträgt die Namen in die Datenbank (für den Filter).
//!
//! Screenshot-Hook `FOTORATING_LOOK_SHOT=<png>`: öffnet den Dialog für einen Beispiel-Look,
//! nimmt ihn auf und beendet das Programm (speichert nichts). `FOTORATING_LOOK_KEYWORDS_SHOT=<png>`
//! ebenso für die Rückfrage „Fuji-Look als Stichwort“ mit erfundenen Zahlen.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Key, RichText};
use fotocore::filter::Cond;
use fotocore::fuji_look::{self, Collection, Recipe};
use fotocore::look_keywords::{self, Preview};
use fotocore::theme::{font, space};
use fotocore::{tr, trn};

use super::info::{self, Section};
use super::{App, Mode};
use crate::style as st;

#[derive(Default)]
pub(super) struct LooksUi {
    collection: Collection,
    /// Änderungszeit der geladenen Datei (`Some(None)` = es gibt noch keine)
    loaded: Option<Option<SystemTime>>,
    checked: Option<Instant>,
    naming: Option<Naming>,
    shot: Option<(Instant, bool)>,
    /// Rückfrage vor dem Einschalten von „Fuji-Look als Stichwort“
    keywords_ask: Option<Preview>,
}

/// Dialog „Look benennen“.
struct Naming {
    recipe: Recipe,
    name: String,
    error: Option<String>,
    focus_set: bool,
}

/// fujiSims neben der laufenden fotoLib (fehlt es, gibt es die Knöpfe nicht).
pub(super) fn fujisims() -> Option<PathBuf> {
    fotocore::os::sibling_exe("fujisims").filter(|p| p.is_file())
}

impl App {
    /// Sammlung neu laden, wenn die Datei sich geändert hat.
    pub(super) fn poll_looks(&mut self) {
        let l = &mut self.looks;
        if l.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        l.checked = Some(Instant::now());
        let mtime = std::fs::metadata(fuji_look::collection_path()).and_then(|m| m.modified()).ok();
        if l.loaded == Some(mtime) {
            return;
        }
        l.loaded = Some(mtime);
        match Collection::load() {
            Ok(c) => self.set_looks(c),
            Err(e) => log::warn!("Look-Sammlung: {e:#}"),
        }
    }

    fn set_looks(&mut self, c: Collection) {
        if let Err(e) = fuji_look::sync_names(&self.lib.conn, &c) {
            // z. B. Datenbank gerade gesperrt: beim nächsten Nachsehen erneut
            log::warn!("Look-Namen in die Datenbank übertragen: {e:#}");
            self.looks.loaded = None;
        }
        self.looks.collection = c;
    }

    /// Zeilen der Info-Spalte unter der Überschrift „FUJI-LOOK“.
    pub(super) fn info_look(&mut self, ui: &mut egui::Ui, recipe: &Recipe) {
        let key = recipe.key();
        let hidden = self.settings.info_hidden.clone();
        let found = self.looks.collection.best_match(recipe).map(|m| (m.profile.name.clone(), m.diff));
        let exact = matches!(&found, Some((_, d)) if d.is_empty());
        match &found {
            Some((name, diff)) if diff.is_empty() => {
                ui.add(egui::Label::new(RichText::new(name).font(st::semibold(font::BODY + 1.0)).color(st::TEXT)).wrap());
            }
            Some((name, diff)) => {
                ui.add(egui::Label::new(RichText::new(tr!("ähnlich wie „{name}“", name)).color(st::TEXT)).wrap());
                for (what, here, there) in diff.iter().filter(|_| info::shown(&hidden, "look.diff")) {
                    ui.add(egui::Label::new(RichText::new(tr!("{what}: {here} statt {there}", what, here, there)).font(st::body(font::SMALL)).color(st::MUTED)).wrap());
                }
            }
            None => {
                ui.label(RichText::new(tr!("noch ohne Namen")).color(st::MUTED));
            }
        }
        ui.add_space(space::XS);
        let (mut name_it, mut find) = (false, false);
        if info::shown(&hidden, "look.buttons") {
            ui.horizontal_wrapped(|ui| {
                name_it = ui
                    .small_button(if exact { tr!("Umbenennen …") } else { tr!("Look benennen …") })
                    .on_hover_text(tr!("Diesen Einstellungen einen Namen geben, z. B. den des Profils in der Kamera. Er erscheint bei allen Fotos mit genau diesem Look."))
                    .clicked();
                find = ui.small_button(tr!("Fotos mit diesem Look")).on_hover_text(tr!("Diese Ansicht auf Fotos mit genau denselben Bildeinstellungen filtern")).clicked();
                if let Some(exe) = fujisims()
                    && ui.small_button("fujiSims").on_hover_text(tr!("Look-Sammlung öffnen: Profile aus der Kamera lesen, Rezepte einfügen, auf die Kamera speichern")).clicked()
                    && let Err(e) = std::process::Command::new(exe).arg("--look").arg(&key).spawn()
                {
                    log::warn!("fujiSims starten: {e}");
                }
            });
        }
        ui.add_space(space::XS);
        egui::Grid::new("info-look").num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
            for (k, v) in recipe.rows().into_iter().filter(|r| info::row_shown(&hidden, Section::Look, r.0)) {
                info::row_label(ui, Section::Look, k);
                ui.add(egui::Label::new(RichText::new(v).color(st::TEXT)).wrap());
                ui.end_row();
            }
        });
        if name_it {
            let name = found.filter(|_| exact).map(|f| f.0).unwrap_or_default();
            self.looks.naming = Some(Naming { recipe: recipe.clone(), name, error: None, focus_set: false });
        }
        if find {
            // Filterwert wie im Feld „Fuji-Look“: Name des ersten Profils mit diesen Einstellungen
            let named = self.looks.collection.profiles.iter().find(|p| !p.name.trim().is_empty() && p.recipe.key() == key).map(|p| p.name.trim().to_string());
            self.query.conds.retain(|c| c.field != "look");
            self.query.conds.push(Cond::one_of("look", vec![named.unwrap_or_else(|| recipe.short())]));
            self.filter_bar = true;
            self.mode = Mode::Grid;
            self.query_dirty = Some(Instant::now());
        }
    }

    pub(super) fn ui_look_dialog(&mut self, ctx: &egui::Context) {
        self.run_look_shot(ctx);
        let Some(d) = &mut self.looks.naming else { return };
        let (mut save, mut close) = (false, false);
        fotocore::ui_kit::dialog(ctx, "look-name", 460.0, false, |ui| {
            ui.label(RichText::new(tr!("Look benennen")).font(st::semibold(font::TITLE)));
            ui.add(egui::Label::new(RichText::new(d.recipe.short()).color(st::MUTED)).wrap());
            ui.add_space(space::S);
            let r = ui.add(fotocore::ui_kit::text_field(&mut d.name).desired_width(f32::INFINITY).hint_text(tr!("z. B. C1 – Straße")));
            if !d.focus_set {
                r.request_focus();
                d.focus_set = true;
            }
            if let Some(e) = &d.error {
                ui.label(RichText::new(e).color(st::REJECT));
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                let ok = !d.name.trim().is_empty();
                save = ui.add_enabled(ok, egui::Button::new(RichText::new(tr!("Speichern")).strong())).clicked() || ok && ui.input(|i| i.key_pressed(Key::Enter));
                close = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if save {
            let (recipe, name) = (d.recipe.clone(), d.name.clone());
            match Collection::update(|c| c.name_look(&recipe, &name)) {
                Ok(c) => {
                    self.looks.naming = None;
                    self.set_looks(c);
                }
                Err(e) => d.error = Some(tr!("Speichern fehlgeschlagen: {e}", e = format!("{e:#}"))),
            }
        } else if close {
            self.looks.naming = None;
        }
    }

    /// Kästchen „Fuji-Look als Stichwort“ in den Einstellungen. Einschalten fragt erst nach.
    pub(super) fn look_keywords_setting(&mut self, ui: &mut egui::Ui) {
        let mut on = self.settings.look_keywords;
        let changed = ui
            .checkbox(&mut on, tr!("Fuji-Look als Stichwort"))
            .on_hover_text(tr!("Fotos mit einem benannten Fuji-Look bekommen ein Stichwort wie „fuji_sommer“ in der XMP-Sidecar. Bilddateien bleiben unverändert."))
            .changed();
        if !changed {
            return;
        }
        if !on {
            self.settings.look_keywords = false;
            self.settings.save();
            return;
        }
        match look_keywords::preview(&self.lib.conn) {
            Ok(p) => self.looks.keywords_ask = Some(p),
            Err(e) => self.set_status(tr!("Betroffene Fotos zählen: {e}", e = format!("{e:#}")), true),
        }
    }

    /// Rückfrage mit der Zahl der betroffenen Fotos, bevor Sidecars geschrieben werden.
    pub(super) fn ui_look_keywords_ask(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.looks.keywords_ask else { return };
        let (mut yes, mut close) = (false, false);
        fotocore::ui_kit::dialog(ctx, "look-keywords", 480.0, false, |ui| {
            ui.label(RichText::new(tr!("Fuji-Look als Stichwort")).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            let text = trn!(p.photos, "{n} Foto bekommt jetzt ein Stichwort in seiner XMP-Sidecar.", "{n} Fotos bekommen jetzt ein Stichwort in ihrer XMP-Sidecar.");
            ui.add(egui::Label::new(RichText::new(text).strong()).wrap());
            ui.label(RichText::new(tr!("Bilddateien dazu (RAW und JPG einzeln): {n}. Sie bleiben unverändert.", n = p.files)).color(st::MUTED));
            ui.add_space(space::S);
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                egui::Grid::new("look-keywords-list").num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
                    for (k, n) in &p.keywords {
                        ui.label(k);
                        ui.label(RichText::new(n.to_string()).color(st::MUTED));
                        ui.end_row();
                    }
                });
            });
            ui.add_space(space::S);
            ui.add(egui::Label::new(tr!("Danach gilt es auch für neue Fotos und neu benannte Looks. Benennst du einen Look um, wird nur das automatisch gesetzte Stichwort ersetzt. Ausschalten entfernt nichts.")).wrap());
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                yes = ui.button(RichText::new(tr!("Einschalten und schreiben")).strong()).clicked();
                close = ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        });
        if yes {
            self.settings.look_keywords = true;
            self.settings.save();
        }
        if yes || close {
            self.looks.keywords_ask = None;
        }
    }

    /// Screenshot-Hooks `FOTORATING_LOOK_SHOT` und `FOTORATING_LOOK_KEYWORDS_SHOT` (siehe Modul-Doku).
    fn run_look_shot(&mut self, ctx: &egui::Context) {
        let keywords = std::env::var_os("FOTORATING_LOOK_KEYWORDS_SHOT").map(PathBuf::from);
        let ask = keywords.is_some();
        let Some(path) = keywords.or_else(|| std::env::var_os("FOTORATING_LOOK_SHOT").map(PathBuf::from)) else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        if ask {
            self.looks.keywords_ask = Some(Preview { photos: 120, files: 240, keywords: vec![("fuji_sommer".into(), 100), ("fuji_abend".into(), 20)] });
            self.ui_look_keywords_ask(ctx);
        } else if self.looks.naming.is_none() {
            let recipe = Recipe { film: 0x0B, dr: 400, color: 20, ..Recipe::default() };
            self.looks.naming = Some(Naming { recipe, name: String::new(), error: None, focus_set: false });
        }
        let (at, taken) = self.looks.shot.get_or_insert((Instant::now(), false));
        if at.elapsed() > Duration::from_secs(3) && !*taken {
            *taken = true;
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        }
        if at.elapsed() > Duration::from_secs(5) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}
