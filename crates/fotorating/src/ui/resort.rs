//! „Ordner umsortieren“: Fotos eines bestehenden Ordners nach einem Schema (wie beim
//! fotoSync-Import) neu einsortieren. Eigene Maske mit gespeicherten Vorlagen (Zielordner,
//! Ordner- und Dateinamen-Muster), Prüfung mit Konflikt-/Duplikatvergleich und Auswahl je
//! Konflikt, danach Verschieben im Hintergrund. Der Zielordner kommt in die Library.
//! Die Arbeit macht [`fotocore::resort`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Key, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use fotocore::resort::{self, Action, Existing, Plan, Preset, Report};
use fotocore::theme::{font, radius, space};
use fotocore::{tr, trn};

use super::App;
use crate::loader::Level;
use crate::style as st;

enum Stage {
    Setup,
    Planning { rx: Receiver<Result<Plan, String>>, progress: Arc<Mutex<(usize, usize)>> },
    Review { plan: Plan, tab: ReviewTab },
    Running { rx: Receiver<Report>, progress: Arc<Mutex<(usize, usize, String)>> },
    Done(Report),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewTab {
    Conflicts,
    Moves,
}

pub(super) struct ResortDialog {
    source: PathBuf,
    /// bearbeitete Vorlage
    preset: Preset,
    /// Index der gespeicherten Vorlage, von der `preset` stammt
    sel: Option<usize>,
    patterns_text: String,
    /// Name für „Als neue Vorlage speichern“ (Eingabe offen)
    new_name: Option<String>,
    stage: Stage,
    error: Option<String>,
    /// Ereignis für `{event}` (leer = aus dem Ordnernamen bzw. keins)
    event: String,
    /// Vorschläge: zuletzt in fotoSync verwendete und Ereignisse anderer Ordner
    event_suggestions: Vec<String>,
    /// Ereignisfeld beim ersten Anzeigen fokussieren
    event_focus: bool,
    /// Beschreibungen der Seiten je Konflikt (einmal von der Platte gelesen)
    info: HashMap<(usize, bool), String>,
}

/// Bildschirmfotos der Maske (`FOTORATING_RESORT_SHOTS=<ordner>` + `FOTORATING_RESORT_SRC=<quelle>`,
/// optional `FOTORATING_RESORT_TARGET=<ziel>` und `FOTORATING_RESORT_RUN=1` zum Ausführen).
pub(super) struct ResortShots {
    dir: PathBuf,
    step: usize,
    at: Instant,
    taken: bool,
}

impl ResortShots {
    pub(super) fn from_env() -> Option<ResortShots> {
        std::env::var_os("FOTORATING_RESORT_SHOTS").map(|d| ResortShots { dir: PathBuf::from(d), step: 0, at: Instant::now(), taken: false })
    }
}

/// Vorlage aus den fotoSync-Einstellungen (`config.toml`), sonst die eingebaute.
fn fotosync_preset() -> Preset {
    let text = std::fs::read_to_string(fotocore::paths::app_dir().join("config.toml")).unwrap_or_default();
    let Ok(t) = toml::from_str::<toml::Table>(&text) else { return Preset::default() };
    let d = Preset::default();
    let s = |k: &str, def: String| t.get(k).and_then(|v| v.as_str()).map(str::to_string).unwrap_or(def);
    let photo = s("photo_folder", format!("{}\\{}", d.target, d.folder));
    let video = s("video_folder", photo.clone());
    let file = s("file_name", d.file_name.clone());
    let pats: Vec<String> = t
        .get("remove_patterns")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or(d.remove_patterns.clone());
    Preset::from_fotosync(&photo, &video, &file, &pats)
}

/// Die letzten Pfadteile (`…\2025\06\20250614\DSCF0001`).
pub(super) fn short_path(p: &Path, parts: usize) -> String {
    let v: Vec<String> = p.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
    if v.len() <= parts + 1 {
        return p.display().to_string();
    }
    format!("…\\{}", v[v.len() - parts..].join("\\"))
}

/// Datei für die Vorschau (JPEG/HEIF vor RAW, Video zuletzt).
pub(super) fn display_file(files: &[PathBuf]) -> Option<&Path> {
    let rank = |p: &PathBuf| {
        let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        match e.as_str() {
            "jpg" | "jpeg" => 0,
            "hif" | "heif" | "heic" | "png" => 1,
            _ if fotocore::group::video_extensions().any(|v| v == e) => 3,
            _ => 2,
        }
    };
    files.iter().min_by_key(|p| rank(p)).map(PathBuf::as_path)
}

/// Kurzinfo einer Seite: Formate, Größe, Datum, Bewertung.
fn describe(files: &[PathBuf]) -> String {
    let mut fmts: Vec<String> = files.iter().filter_map(|f| f.extension().map(|e| e.to_string_lossy().to_uppercase())).collect();
    fmts.sort();
    let size: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    let mtime = files
        .iter()
        .filter_map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
        .min()
        .map(|t| chrono::DateTime::<chrono::Local>::from(t).format(tr!("%d.%m.%Y %H:%M")).to_string())
        .unwrap_or_default();
    let mut s = format!("{} · {} · {mtime}", fmts.join("+"), fotocore::size_text(size));
    if let Some(f) = files.first() {
        let folder = f.parent().unwrap_or(Path::new(""));
        let stem = f.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let exts = fotocore::rating::extensions(files);
        if let Some(l) = fotocore::rating::read(folder, &stem, &exts) {
            if l.rating > 0 {
                s.push_str(&format!(" · {}", st::stars(l.rating)));
            }
            match l.pick {
                fotocore::xmp::Pick::Accepted => s.push_str(" · ✔ Pick"),
                fotocore::xmp::Pick::Rejected => s.push_str(" · ✖ Reject"),
                _ => {}
            }
        }
    }
    s
}

impl App {
    /// Maske für einen Ordner öffnen.
    pub(super) fn open_resort(&mut self, source: &Path) {
        if self.settings.resort_presets.is_empty() {
            self.settings.resort_presets.push(fotosync_preset());
            self.settings.save();
        }
        let i = self.settings.resort_last.min(self.settings.resort_presets.len() - 1);
        let preset = self.settings.resort_presets[i].clone();
        // Ereignis vorschlagen: aus dem Namen des Quellordners (z. B. „20250614_Ausflug“)
        let event = source.file_name().map(|n| crate::event::split_name(&n.to_string_lossy()).1).unwrap_or_default();
        let mut event_suggestions = crate::event::recent_events();
        for f in &self.folders {
            if let Some(n) = f.path.file_name() {
                let e = crate::event::split_name(&n.to_string_lossy()).1;
                if !e.is_empty() && !event_suggestions.iter().any(|s| s.eq_ignore_ascii_case(&e)) {
                    event_suggestions.push(e);
                }
            }
        }
        event_suggestions.truncate(60);
        self.resort = Some(ResortDialog {
            event,
            event_suggestions,
            event_focus: true,
            source: source.to_path_buf(),
            patterns_text: preset.remove_patterns.join("\n"),
            preset,
            sel: Some(i),
            new_name: None,
            stage: Stage::Setup,
            error: None,
            info: HashMap::new(),
        });
    }

    pub(super) fn ui_resort(&mut self, ctx: &egui::Context) {
        self.run_resort_shots(ctx);
        let Some(d) = &mut self.resort else { return };
        // Hintergrundarbeit abholen
        match &mut d.stage {
            Stage::Planning { rx, .. } => {
                if let Ok(r) = rx.try_recv() {
                    match r {
                        Ok(plan) => {
                            let tab = if plan.conflicts() > 0 { ReviewTab::Conflicts } else { ReviewTab::Moves };
                            d.stage = Stage::Review { plan, tab };
                        }
                        Err(e) => {
                            d.error = Some(e);
                            d.stage = Stage::Setup;
                        }
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            Stage::Running { rx, .. } => {
                if let Ok(rep) = rx.try_recv() {
                    d.stage = Stage::Done(rep);
                    self.after_resort();
                    return;
                }
                ctx.request_repaint_after(Duration::from_millis(150));
            }
            _ => {}
        }
        let mut close = false;
        let screen = ctx.content_rect();
        let w = (screen.width() - 80.0).clamp(640.0, 1100.0);
        let h = (screen.height() - 120.0).clamp(420.0, 860.0);
        let body = |this: &mut Self, ui: &mut egui::Ui, close: &mut bool| {
            let Some(d) = &this.resort else { return };
            ui.label(RichText::new(tr!("Ordner umsortieren")).font(st::semibold(font::TITLE)));
            ui.label(RichText::new(d.source.display().to_string()).color(st::MUTED));
            ui.add_space(space::S);
            match &this.resort.as_ref().unwrap().stage {
                Stage::Setup => *close = this.ui_resort_setup(ui),
                Stage::Planning { progress, .. } => {
                    let (n, t) = *progress.lock().unwrap();
                    ui.label(tr!("Prüfe Aufnahmen und Ziele (Duplikate werden Byte für Byte verglichen) …"));
                    ui.add_space(space::XS);
                    ui.add(egui::ProgressBar::new(if t > 0 { n as f32 / t as f32 } else { 0.0 }).text(format!("{n} / {t}")));
                }
                Stage::Review { .. } => {
                    let h = ui.max_rect().height();
                    *close = this.ui_resort_review(ui, h);
                }
                Stage::Running { progress, .. } => {
                    let (n, t, f) = progress.lock().unwrap().clone();
                    ui.label(tr!("Sortiere um …"));
                    ui.add_space(space::XS);
                    ui.add(egui::ProgressBar::new(if t > 0 { n as f32 / t as f32 } else { 0.0 }).text(format!("{n} / {t}")));
                    ui.add(egui::Label::new(RichText::new(f).color(st::FAINT).size(font::CAPTION)).truncate());
                }
                Stage::Done(_) => *close = this.ui_resort_done(ui),
            }
        };
        // Nur die Prüfliste braucht viel Platz (Größe änderbar); Maske, Fortschritt und
        // Ergebnis sind so groß wie ihr Inhalt.
        match &d.stage {
            Stage::Review { .. } => fotocore::ui_kit::dialog_sized(ctx, "resort-dialog", Vec2::new(w, h), |ui| body(self, ui, &mut close)),
            Stage::Setup => fotocore::ui_kit::dialog(ctx, "resort-setup", 720.0, false, |ui| body(self, ui, &mut close)),
            _ => fotocore::ui_kit::dialog(ctx, "resort-progress", 520.0, false, |ui| body(self, ui, &mut close)),
        }
        if close {
            self.resort = None;
        }
    }

    // ----- Maske --------------------------------------------------------------

    fn ui_resort_setup(&mut self, ui: &mut egui::Ui) -> bool {
        let mut close = false;
        let mut start = false;
        let presets = self.settings.resort_presets.clone();
        let mut save_presets: Option<(Vec<Preset>, usize)> = None;
        let d = self.resort.as_mut().unwrap();
        // Vorlagen
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Vorlage")).color(st::MUTED));
            let cur = d.sel.and_then(|i| presets.get(i)).map(|p| fotocore::i18n::t(&p.name).to_string()).unwrap_or_else(|| tr!("(neu)").into());
            egui::ComboBox::from_id_salt("resort-preset").width(220.0).selected_text(cur).show_ui(ui, |ui| {
                for (i, p) in presets.iter().enumerate() {
                    if ui.selectable_label(d.sel == Some(i), fotocore::i18n::t(&p.name)).clicked() {
                        d.sel = Some(i);
                        d.preset = p.clone();
                        d.patterns_text = p.remove_patterns.join("\n");
                        save_presets = Some((presets.clone(), i));
                    }
                }
            });
            d.preset.remove_patterns = d.patterns_text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            let saved = d.sel.and_then(|i| presets.get(i));
            let dirty = saved != Some(&d.preset);
            if dirty {
                ui.label(RichText::new(tr!("● geändert")).color(st::WARNING));
            }
            if let Some(i) = d.sel
                && ui.add_enabled(dirty, egui::Button::new(tr!("Speichern"))).on_hover_text(tr!("Änderungen in dieser Vorlage speichern")).clicked()
            {
                let mut v = presets.clone();
                v[i] = d.preset.clone();
                save_presets = Some((v, i));
            }
            if ui.button(tr!("Als neue Vorlage …")).clicked() {
                d.new_name = Some(String::new());
            }
            if let Some(i) = d.sel
                && presets.len() > 1
                && ui.button(RichText::new(tr!("Löschen")).color(st::REJECT)).on_hover_text(tr!("Diese Vorlage entfernen")).clicked()
            {
                let mut v = presets.clone();
                v.remove(i);
                let j = i.min(v.len() - 1);
                d.preset = v[j].clone();
                d.patterns_text = d.preset.remove_patterns.join("\n");
                d.sel = Some(j);
                save_presets = Some((v, j));
            }
        });
        if let Some(mut name) = d.new_name.take() {
            let mut keep = true;
            ui.horizontal(|ui| {
                ui.label(tr!("Name:"));
                let r = ui.add(fotocore::ui_kit::text_field(&mut name).hint_text(tr!("z. B. Handy-Fotos")).desired_width(220.0));
                r.request_focus();
                let ok = !name.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new(tr!("Anlegen"))).clicked() || (ok && r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                    let mut p = d.preset.clone();
                    p.name = name.trim().to_string();
                    let mut v = presets.clone();
                    v.push(p.clone());
                    d.preset = p;
                    d.sel = Some(v.len() - 1);
                    save_presets = Some((v.clone(), v.len() - 1));
                    keep = false;
                } else if ui.button(tr!("Abbrechen")).clicked() {
                    keep = false;
                }
            });
            if keep {
                d.new_name = Some(name);
            }
        }
        ui.add_space(space::S);
        // Felder
        let pick = |ui: &mut egui::Ui, v: &mut String, title: &str| {
            if ui.small_button("…").on_hover_text(tr!("Ordner wählen")).clicked()
                && let Some(f) = rfd::FileDialog::new().set_title(title).pick_folder()
            {
                *v = f.display().to_string();
            }
        };
        egui::Grid::new("resort-fields").num_columns(2).spacing([space::M, space::S]).show(ui, |ui| {
            ui.label(tr!("Zielordner"));
            ui.horizontal(|ui| {
                ui.add(fotocore::ui_kit::text_field(&mut d.preset.target).hint_text(tr!("z. B. D:\\Fotos\\Catalog")).desired_width(520.0));
                pick(ui, &mut d.preset.target, tr!("Zielordner wählen"));
                ui.label(RichText::new(tr!("kommt in die Library")).color(st::FAINT).size(font::CAPTION));
            });
            ui.end_row();
            ui.label(tr!("Ordner-Muster"));
            ui.add(fotocore::ui_kit::text_field(&mut d.preset.folder).font(egui::TextStyle::Monospace).desired_width(520.0));
            ui.end_row();
            ui.label(tr!("Dateiname"));
            ui.horizontal(|ui| {
                ui.add(fotocore::ui_kit::text_field(&mut d.preset.file_name).font(egui::TextStyle::Monospace).desired_width(520.0));
                ui.label(RichText::new(tr!("+ Endung")).color(st::FAINT).size(font::CAPTION));
            });
            ui.end_row();
            ui.label(tr!("Videos nach"));
            ui.horizontal(|ui| {
                ui.add(fotocore::ui_kit::text_field(&mut d.preset.video_target).hint_text(tr!("leer = wie Fotos")).desired_width(520.0));
                pick(ui, &mut d.preset.video_target, tr!("Zielordner für Videos wählen"));
            });
            ui.end_row();
            ui.label(tr!("Aus Namen entfernen")).on_hover_text(tr!("Reguläre Ausdrücke, je Zeile einer – wirken auf {{name}}"));
            ui.add(fotocore::ui_kit::text_area(&mut d.patterns_text).font(egui::TextStyle::Monospace).desired_rows(2).desired_width(520.0));
            ui.end_row();
        });
        // Ereignis abfragen, wenn ein Muster {event} enthält
        if d.preset.uses_event() {
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Ereignis")).strong());
                let hint = if d.preset.keep_event { tr!("leer = je Ordner aus dem bisherigen Ordnernamen") } else { tr!("leer = ohne Ereignis") };
                let r = ui.add(fotocore::ui_kit::text_field(&mut d.event).hint_text(hint).desired_width(360.0));
                if d.event_focus {
                    r.request_focus();
                    d.event_focus = false;
                }
                ui.label(RichText::new(tr!("gilt für alle Fotos dieses Laufs")).color(st::FAINT).size(font::CAPTION));
            });
            let typed = d.event.trim().to_lowercase();
            let matches: Vec<String> = d
                .event_suggestions
                .iter()
                .filter(|s| typed.is_empty() || s.to_lowercase().contains(&typed))
                .filter(|s| s.to_lowercase() != typed)
                .take(10)
                .cloned()
                .collect();
            if !matches.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(62.0);
                    for s in matches {
                        if ui.small_button(&s).clicked() {
                            d.event = s;
                        }
                    }
                });
            }
        }
        ui.add_space(space::XS);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut d.preset.subfolders, tr!("Unterordner einbeziehen"));
            ui.add_enabled(d.preset.subfolders, egui::Checkbox::new(&mut d.preset.keep_subfolders, tr!("Unterordner erhalten")))
                .on_hover_text(tr!("Fotos aus Unterordnern (z. B. „auswahl\\gruppe“) landen im gleichen Unterordner unter ihrem neuen Zielordner – sonst direkt im Zielordner"));
            ui.checkbox(&mut d.preset.keep_event, tr!("Ereignis aus dem Ordnernamen übernehmen"));
            ui.checkbox(&mut d.preset.remove_empty_dirs, tr!("Leere Ordner danach entfernen"));
        });
        egui::CollapsingHeader::new(tr!("Platzhalter")).id_salt("resort-placeholders").show(ui, |ui| {
            ui.label(RichText::new(fotocore::naming::PLACEHOLDER_HELP).color(st::MUTED).size(font::CAPTION));
        });
        ui.add_space(space::S);
        let example = d.preset.example_with_event(&d.event);
        match &example {
            Ok(e) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr!("Beispiel:")).color(st::MUTED));
                    // umbrechen statt das Fenster zu verbreitern
                    ui.add(egui::Label::new(RichText::new(e).monospace()).wrap_mode(egui::TextWrapMode::Wrap));
                });
            }
            Err(e) => {
                ui.label(RichText::new(e).color(st::REJECT));
            }
        }
        if let Some(e) = &d.error {
            ui.label(RichText::new(e).color(st::REJECT));
        }
        ui.add_space(space::M);
        ui.horizontal(|ui| {
            if ui.add_enabled(example.is_ok(), egui::Button::new(RichText::new(tr!("Prüfen …")).strong())).on_hover_text(tr!("Ziele berechnen und Konflikte suchen – noch wird nichts verschoben")).clicked() {
                start = true;
            }
            if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
            }
        });
        if let Some((v, i)) = save_presets {
            self.settings.resort_presets = v;
            self.settings.resort_last = i;
            self.settings.save();
        }
        if start {
            self.start_resort_plan();
        }
        close
    }

    fn start_resort_plan(&mut self) {
        let Some(d) = &mut self.resort else { return };
        d.error = None;
        d.info.clear();
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Mutex::new((0, 0)));
        let (src, preset, p2) = (d.source.clone(), d.preset.clone(), progress.clone());
        let event = if preset.uses_event() { d.event.trim().to_string() } else { String::new() };
        std::thread::spawn(move || {
            let r = resort::plan_with_event(&src, &preset, &event, |n, t| *p2.lock().unwrap() = (n, t)).map(|mut plan| {
                // Duplikate in bevorzugten Ordnern (Reiter „Duplikate“) dazunehmen
                let found = fotocore::library::Library::open_default().and_then(|lib| {
                    let prefs = fotocore::dups::preferred(&lib)?;
                    resort::mark_preferred_duplicates(&mut plan, &lib, &prefs)
                });
                match found {
                    Ok(n) if n > 0 => log::info!("Umsortieren: {n} Duplikate in bevorzugten Ordnern"),
                    Ok(_) => {}
                    Err(e) => plan.errors.push(tr!("Bevorzugte Ordner prüfen: {e}", e = format!("{e:#}"))),
                }
                plan
            });
            let r = r.map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
        });
        d.stage = Stage::Planning { rx, progress };
    }

    // ----- Prüfung ------------------------------------------------------------

    fn ui_resort_review(&mut self, ui: &mut egui::Ui, h: f32) -> bool {
        let mut close = false;
        let mut back = false;
        let mut run = false;
        let d = self.resort.as_mut().unwrap();
        let Stage::Review { plan, tab } = &mut d.stage else { return false };
        let moves = plan.items.iter().filter(|i| i.conflict.is_none()).count();
        let (conf, dups) = (plan.conflicts(), plan.duplicates());
        ui.label(tr!(
            "{total} Aufnahmen · {correct} schon richtig · {moves} zu verschieben · {conf} Konflikte, davon {dups} Duplikate (byte-gleich)",
            total = plan.total,
            correct = plan.correct,
            moves,
            conf,
            dups
        ));
        for e in plan.errors.iter().take(3) {
            ui.label(RichText::new(e).color(st::REJECT).size(font::CAPTION));
        }
        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            ui.selectable_value(tab, ReviewTab::Conflicts, tr!("Konflikte ({conf})", conf));
            ui.selectable_value(tab, ReviewTab::Moves, tr!("Verschieben ({moves})", moves));
            if *tab == ReviewTab::Conflicts && conf > 0 {
                ui.separator();
                ui.label(RichText::new(tr!("Alle:")).color(st::MUTED));
                // Knopf je Gruppe (Duplikate/verschiedene/alle) und Aktion; gesperrt, wenn schon alle so stehen
                let mut bulk = |ui: &mut egui::Ui, label: &str, tip: &str, which: fn(&resort::Conflict) -> bool, a: Action| {
                    let hit = |it: &resort::Item| it.conflict.as_ref().is_some_and(which);
                    let total = plan.items.iter().filter(|it| hit(it)).count();
                    let change = plan.items.iter().filter(|it| hit(it) && it.action != a).count();
                    if total == 0 {
                        return;
                    }
                    let tip = if change == 0 { tr!("{tip}\n\nAlle {total} stehen schon so.", tip, total) } else { tr!("{tip}\n\nÄndert {change} von {total}.", tip, change, total) };
                    if ui.add_enabled(change > 0, egui::Button::new(format!("{label} ({total})")).small()).on_hover_text(tip).on_disabled_hover_text(tr!("Alle stehen schon so")).clicked() {
                        for it in plan.items.iter_mut().filter(|it| it.conflict.as_ref().is_some_and(which)) {
                            it.action = a;
                        }
                    }
                };
                bulk(
                    ui,
                    tr!("Duplikate: vorhandene behalten"),
                    tr!("Byte-gleiche Aufnahmen: die neue kommt in den Papierkorb, fehlende Formate wandern zur vorhandenen. Das ist schon der Vorschlag."),
                    |c| c.identical,
                    Action::KeepExisting,
                );
                bulk(
                    ui,
                    tr!("Verschiedene: vorhandene behalten"),
                    tr!("Gleicher Name, aber anderer Inhalt: die neue Aufnahme kommt trotzdem in den Papierkorb. Nur wählen, wenn die vorhandenen sicher die richtigen sind."),
                    |c| !c.identical,
                    Action::KeepExisting,
                );
                bulk(
                    ui,
                    tr!("Verschiedene: beide behalten"),
                    tr!("Gleicher Name, anderer Inhalt: die neue bekommt einen Namen mit _1, _2 … (Vorschlag)."),
                    |c| !c.identical,
                    Action::KeepBoth,
                );
                bulk(ui, tr!("Alle überspringen"), tr!("Die neuen Aufnahmen bleiben, wo sie sind."), |_| true, Action::Skip);
            }
        });
        ui.add_space(space::XS);
        let list_h = (h - 260.0).max(200.0);
        let conflicts: Vec<usize> = plan.items.iter().enumerate().filter(|(_, i)| i.conflict.is_some()).map(|(k, _)| k).collect();
        let tab = *tab;
        if tab == ReviewTab::Moves {
            let rows: Vec<usize> = plan.items.iter().enumerate().filter(|(_, i)| i.conflict.is_none()).map(|(k, _)| k).collect();
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show_rows(ui, 18.0, rows.len(), |ui, range| {
                for &k in &rows[range] {
                    let it = &plan.items[k];
                    let src = it.src.folder.join(&it.src.stem);
                    let rel = it.src.folder.strip_prefix(&plan.root).map(|r| r.join(&it.src.stem)).unwrap_or(src);
                    ui.label(RichText::new(format!("{}  →  {}", rel.display(), it.dest_folder.join(&it.dest_stem).display())).size(font::CAPTION).color(st::MUTED));
                }
            });
            if rows.is_empty() {
                ui.label(RichText::new(tr!("Nichts zu verschieben")).color(st::FAINT));
            }
        } else if conflicts.is_empty() {
            ui.label(RichText::new(tr!("Keine Konflikte – alle Ziele sind frei.")).color(st::FAINT));
        } else {
            self.ui_resort_conflicts(ui, &conflicts, list_h);
        }
        let d = self.resort.as_mut().unwrap();
        let Stage::Review { plan, .. } = &d.stage else { return false };
        // Zusammenfassung der Auswahl
        let trash = plan.to_trash();
        let permanent = trash.iter().filter(|p| !fotocore::os::has_trash(p)).count();
        let both = plan.items.iter().filter(|i| i.conflict.is_some() && i.action == Action::KeepBoth).count();
        let skip = plan.items.iter().filter(|i| i.action == Action::Skip).count();
        let work = plan.items.iter().filter(|i| i.action != Action::Skip).count();
        ui.add_space(space::S);
        ui.separator();
        ui.label(tr!(
            "{n} Aufnahmen werden einsortiert{renamed}{skipped} · {trash} Dateien kommen in den Papierkorb",
            n = moves + both + plan.items.iter().filter(|i| i.action == Action::KeepIncoming).count(),
            renamed = if both > 0 { tr!(" ({both} unter neuem Namen)", both) } else { String::new() },
            skipped = if skip > 0 { tr!(" · {skip} übersprungen", skip) } else { String::new() },
            trash = trash.len() - permanent
        ));
        if permanent > 0 {
            ui.label(RichText::new(tr!("Achtung: {permanent} Dateien liegen auf einem Laufwerk ohne Papierkorb und werden endgültig gelöscht!", permanent)).strong().color(st::REJECT));
        }
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            if ui.add_enabled(work > 0, egui::Button::new(RichText::new(tr!("Umsortieren starten")).strong())).clicked() {
                run = true;
            }
            if ui.button(tr!("Zurück")).clicked() {
                back = true;
            }
            if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                close = true;
            }
        });
        if back {
            self.resort.as_mut().unwrap().stage = Stage::Setup;
        }
        if run {
            self.start_resort_run();
        }
        close
    }

    /// Konfliktliste: links vorhanden, rechts neu, darunter die Auswahl.
    fn ui_resort_conflicts(&mut self, ui: &mut egui::Ui, rows: &[usize], list_h: f32) {
        const ROW: f32 = 156.0;
        const THUMB: f32 = 112.0;
        egui::ScrollArea::vertical().id_salt("resort-conflicts").max_height(list_h).auto_shrink([false, true]).show_rows(ui, ROW, rows.len(), |ui, range| {
            for &k in &rows[range] {
                // Daten der Zeile
                let (existing_files, incoming_files, identical, only, both_stem, dest_stem, src_label, dest_label, which, action) = {
                    let d = self.resort.as_ref().unwrap();
                    let Stage::Review { plan, .. } = &d.stage else { return };
                    let it = &plan.items[k];
                    let c = it.conflict.as_ref().unwrap();
                    let existing: Vec<PathBuf> = match &c.existing {
                        Existing::Disk(f) => f.clone(),
                        Existing::Planned(j) => plan.items[*j].src.media.clone(),
                        Existing::Preferred { files, .. } => files.clone(),
                    };
                    // Art der vorhandenen Seite: 0 = am Ziel, 1 = ebenfalls geplant, 2 = bevorzugter Ordner
                    let (dest_label, which) = match &c.existing {
                        Existing::Disk(_) => (tr!("liegt in: {path}", path = short_path(&it.dest_folder.join(&it.dest_stem), 3)), 0),
                        Existing::Planned(j) => (
                            tr!(
                                "kommt ebenfalls an dieses Ziel, aus: {path}",
                                path = short_path(&plan.items[*j].src.folder.join(&plan.items[*j].src.stem), 3)
                            ),
                            1,
                        ),
                        Existing::Preferred { folder, stem, .. } => (tr!("bevorzugter Ordner: {path}", path = short_path(&folder.join(stem), 3)), 2),
                    };
                    (
                        existing,
                        it.src.media.clone(),
                        c.identical,
                        c.only_incoming.clone(),
                        c.both_stem.clone(),
                        it.dest_stem.clone(),
                        tr!(
                            "liegt noch in: {src}\nsoll nach: {dest}",
                            src = short_path(&it.src.folder.join(&it.src.stem), 3),
                            dest = short_path(&it.dest_folder.join(&it.dest_stem), 3)
                        ),
                        dest_label,
                        which,
                        it.action,
                    )
                };
                let info_l = self.resort_info(k, false, &existing_files);
                let info_r = self.resort_info(k, true, &incoming_files);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW - 6.0), Sense::hover());
                ui.painter().rect_filled(rect, radius::MEDIUM, st::SURFACE);
                let half = (rect.width() - 150.0) / 2.0;
                // links vorhanden, rechts neu
                for (side, files, label, info, x) in [
                    (0, &existing_files, &dest_label, &info_l, rect.left() + 8.0),
                    (1, &incoming_files, &src_label, &info_r, rect.left() + 8.0 + half + 150.0),
                ] {
                    let img = Rect::from_min_size(Pos2::new(x, rect.top() + 8.0), Vec2::splat(THUMB));
                    self.resort_thumb(ui, display_file(files), img);
                    let tx = img.right() + 10.0;
                    let width = half - THUMB - 24.0;
                    let p = ui.painter_at(Rect::from_min_size(Pos2::new(tx, rect.top()), Vec2::new(width, ROW)));
                    let title = if side == 1 {
                        tr!("Wird einsortiert (noch nicht verschoben)")
                    } else if which == 1 {
                        tr!("Wird ebenfalls einsortiert")
                    } else if which == 2 {
                        tr!("★ Schon im bevorzugten Ordner")
                    } else {
                        tr!("Schon am Ziel")
                    };
                    p.text(Pos2::new(tx, rect.top() + 10.0), Align2::LEFT_TOP, title, st::semibold(font::BODY), st::TEXT);
                    let g = ui.painter().layout(label.clone(), FontId::proportional(font::CAPTION), st::MUTED, width);
                    p.galley(Pos2::new(tx, rect.top() + 32.0), g.clone(), st::MUTED);
                    p.text(Pos2::new(tx, rect.top() + 36.0 + g.size().y), Align2::LEFT_TOP, info, FontId::proportional(font::CAPTION), st::FAINT);
                }
                // Mitte: gleich / verschieden
                let mid = Pos2::new(rect.left() + 8.0 + half + 75.0, rect.top() + 50.0);
                let (txt, col) = if identical { (tr!("= identisch"), st::PICK) } else { (tr!("≠ verschieden"), st::WARNING) };
                ui.painter().text(mid, Align2::CENTER_CENTER, txt, st::semibold(font::BODY), col);
                if identical && !only.is_empty() {
                    ui.painter().text(mid + Vec2::new(0.0, 20.0), Align2::CENTER_CENTER, tr!("+ {formats} nur neu", formats = only.join(", ")), FontId::proportional(font::CAPTION), st::MUTED);
                }
                // Auswahl
                let bar = Rect::from_min_size(Pos2::new(rect.left() + 8.0, rect.bottom() - 28.0), Vec2::new(rect.width() - 16.0, 24.0));
                let mut a = action;
                let preferred = which == 2;
                ui.scope_builder(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                    if preferred {
                        let keep_txt = if only.is_empty() {
                            tr!("Im bevorzugten Ordner behalten").to_string()
                        } else {
                            tr!("Im bevorzugten Ordner behalten (+{formats} ergänzen)", formats = only.join(", "))
                        };
                        ui.radio_value(&mut a, Action::KeepExisting, keep_txt)
                            .on_hover_text(tr!("Die neue Aufnahme kommt in den Papierkorb, fehlende Formate wandern in den bevorzugten Ordner"));
                        ui.radio_value(&mut a, Action::KeepBoth, tr!("Trotzdem einsortieren")).on_hover_text(tr!("Als {name} einsortieren – dann gibt es das Foto zweimal", name = dest_stem));
                        ui.radio_value(&mut a, Action::Skip, tr!("Überspringen")).on_hover_text(tr!("Die neue Aufnahme bleibt, wo sie ist"));
                        return;
                    }
                    let keep_txt = if identical && !only.is_empty() {
                        tr!("Vorhandene behalten (+{formats} ergänzen)", formats = only.join(", "))
                    } else {
                        tr!("Vorhandene behalten").into()
                    };
                    ui.radio_value(&mut a, Action::KeepExisting, keep_txt).on_hover_text(tr!("Die neue Aufnahme kommt in den Papierkorb"));
                    ui.radio_value(&mut a, Action::KeepIncoming, tr!("Neue behalten")).on_hover_text(tr!("Ersetzt die vorhandene ({name}) – diese kommt in den Papierkorb", name = dest_stem));
                    ui.radio_value(&mut a, Action::KeepBoth, tr!("Beide behalten ({name})", name = both_stem));
                    ui.radio_value(&mut a, Action::Skip, tr!("Überspringen")).on_hover_text(tr!("Die neue Aufnahme bleibt, wo sie ist"));
                });
                if a != action
                    && let Some(d) = self.resort.as_mut()
                    && let Stage::Review { plan, .. } = &mut d.stage
                {
                    plan.items[k].action = a;
                }
                ui.add_space(6.0);
            }
        });
    }

    fn resort_info(&mut self, k: usize, incoming: bool, files: &[PathBuf]) -> String {
        let d = self.resort.as_mut().unwrap();
        d.info.entry((k, incoming)).or_insert_with(|| describe(files)).clone()
    }

    pub(super) fn resort_thumb(&mut self, ui: &egui::Ui, path: Option<&Path>, area: Rect) {
        let p = ui.painter();
        p.rect_filled(area, radius::SMALL, st::CANVAS);
        let Some(path) = path else { return };
        self.want_image(path, Level::Thumb, 700);
        if let Some((tex, _)) = self.tex.best(path, Level::Screen) {
            let r = super::fit_rect(area, tex.resolution_vec2());
            p.add(egui::epaint::RectShape::filled(r, radius::SMALL, Color32::WHITE).with_texture(tex.id(), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))));
        } else {
            p.rect_stroke(area, radius::SMALL, Stroke::new(1.0, st::BORDER), StrokeKind::Inside);
        }
    }

    // ----- Ausführen ----------------------------------------------------------

    fn start_resort_run(&mut self) {
        let Some(d) = &mut self.resort else { return };
        let Stage::Review { plan, .. } = std::mem::replace(&mut d.stage, Stage::Setup) else { return };
        let preset = d.preset.clone();
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Mutex::new((0, plan.items.len(), String::new())));
        let p2 = progress.clone();
        // Bewertungen, die gerade noch geschrieben werden, sollen mitwandern
        let writes = self.writer.pending();
        log::info!("Umsortieren {} → {}: {} Aufnahmen", plan.root.display(), preset.target, plan.items.len());
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(30);
            while writes.load(std::sync::atomic::Ordering::SeqCst) > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            let lib = fotocore::library::Library::open_default().ok();
            let log_dir = fotocore::paths::log_dir();
            let rep = resort::execute(&plan, &preset, lib.as_ref(), Some(&log_dir), |n, t, f| {
                *p2.lock().unwrap() = (n, t, f.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default());
            });
            let _ = tx.send(rep);
        });
        d.stage = Stage::Running { rx, progress };
    }

    /// Nach dem Lauf: Zielordner in die Library (bzw. den umfassenden Library-Ordner neu einlesen).
    fn after_resort(&mut self) {
        let Some(d) = &self.resort else { return };
        let mut roots_to_scan: Vec<PathBuf> = Vec::new();
        for t in [d.preset.target.trim(), d.preset.video_target.trim()] {
            if t.is_empty() {
                continue;
            }
            let t = PathBuf::from(t);
            if !t.is_dir() {
                continue;
            }
            let root = self.roots.iter().find(|r| fotocore::library::path_under(&t, r)).cloned().unwrap_or(t);
            if !roots_to_scan.contains(&root) {
                roots_to_scan.push(root);
            }
        }
        for r in roots_to_scan {
            self.start_scan(r);
        }
        self.reload_sources();
        self.reload_albums();
        self.faces.reload_all();
        self.face_cache.clear();
        self.reload_groups(None);
    }

    fn ui_resort_done(&mut self, ui: &mut egui::Ui) -> bool {
        let d = self.resort.as_ref().unwrap();
        let Stage::Done(r) = &d.stage else { return false };
        let mut close = false;
        ui.label(RichText::new(if r.errors.is_empty() { tr!("Fertig") } else { tr!("Fertig – mit Fehlern") }).font(st::semibold(font::BODY)));
        ui.add_space(space::XS);
        ui.label(tr!(
            "{moved} Aufnahmen einsortiert{renamed} · {dropped} verworfen · {skipped} übersprungen · {sidecars} Sidecars mitgenommen",
            moved = r.moved,
            renamed = if r.renamed_both > 0 { tr!(" ({both} unter neuem Namen)", both = r.renamed_both) } else { String::new() },
            dropped = r.dropped,
            skipped = r.skipped,
            sidecars = r.sidecars
        ));
        if r.trashed + r.deleted > 0 {
            ui.label(tr!(
                "{trashed} Dateien im Papierkorb{deleted}",
                trashed = r.trashed,
                deleted = if r.deleted > 0 { tr!(", {n} endgültig gelöscht", n = r.deleted) } else { String::new() }
            ));
        }
        if r.removed_dirs > 0 {
            ui.label(trn!(r.removed_dirs, "{n} leerer Ordner entfernt", "{n} leere Ordner entfernt"));
        }
        ui.label(RichText::new(tr!("Der Zielordner wird jetzt in der Library eingelesen (Fortschritt links unten).")).color(st::MUTED));
        if let Some(f) = &r.log_file {
            ui.label(RichText::new(tr!("Protokoll: {path}", path = f.display())).color(st::FAINT).size(font::CAPTION));
        }
        if !r.errors.is_empty() {
            ui.add_space(space::S);
            let lines: Vec<_> = r.errors.iter().map(|e| (fotocore::ui_kit::Status::Error, e.clone())).collect();
            fotocore::ui_kit::log_lines(ui, "resort-errors", &lines, 220.0);
        }
        ui.add_space(space::M);
        if ui.button(tr!("Schließen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Enter)) {
            close = true;
        }
        close
    }

    // ----- Bildschirmfotos ----------------------------------------------------

    fn run_resort_shots(&mut self, ctx: &egui::Context) {
        const NAMES: [&str; 3] = ["resort-1-maske", "resort-2-pruefung", "resort-3-fertig"];
        let Some(s) = &mut self.resort_shots else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        if s.step == 0 && self.resort.is_none() && s.at.elapsed() > Duration::from_millis(1500) {
            if let Some(src) = std::env::var_os("FOTORATING_RESORT_SRC") {
                self.open_resort(Path::new(&src));
                if let (Some(t), Some(d)) = (std::env::var_os("FOTORATING_RESORT_TARGET"), self.resort.as_mut()) {
                    d.preset.target = PathBuf::from(t).display().to_string();
                }
                if let (Ok(e), Some(d)) = (std::env::var("FOTORATING_RESORT_EVENT"), self.resort.as_mut()) {
                    d.event = e;
                }
            }
            let s = self.resort_shots.as_mut().unwrap();
            s.at = Instant::now();
            return;
        }
        // warten, solange im Hintergrund gearbeitet wird
        if self.resort.as_ref().is_some_and(|d| matches!(d.stage, Stage::Planning { .. } | Stage::Running { .. })) {
            self.resort_shots.as_mut().unwrap().at = Instant::now();
            return;
        }
        let s = self.resort_shots.as_mut().unwrap();
        // in der Prüfung auf die Vorschaubilder warten
        let wait = if s.step == 1 { std::env::var("FOTORATING_RESORT_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(15_000) } else { 2500 };
        if !s.taken && s.at.elapsed() > Duration::from_millis(wait) {
            if let Some(name) = NAMES.get(s.step) {
                let path = s.dir.join(format!("{name}.png"));
                ctx.request_screenshot(move |img| {
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                        Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                        other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                    }
                });
            }
            if let Some(d) = &self.resort
                && let Stage::Review { plan, .. } = &d.stage
            {
                log::info!(
                    "Umsortieren geprüft: {} Aufnahmen, {} richtig, {} Einträge, {} Konflikte, {} Duplikate, Papierkorb {}",
                    plan.total,
                    plan.correct,
                    plan.items.len(),
                    plan.conflicts(),
                    plan.duplicates(),
                    plan.to_trash().len()
                );
            }
            if let Some(d) = &self.resort
                && let Stage::Done(r) = &d.stage
            {
                log::info!("Umsortieren fertig: {r:?}");
            }
            s.taken = true;
            s.at = Instant::now();
            return;
        }
        if s.taken && s.at.elapsed() > Duration::from_millis(3500) {
            s.step += 1;
            s.at = Instant::now();
            s.taken = false;
            match s.step {
                1 => self.start_resort_plan(),
                2 => {
                    if std::env::var_os("FOTORATING_RESORT_RUN").is_some() {
                        self.start_resort_run();
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
    }
}
