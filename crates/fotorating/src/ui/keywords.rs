//! Stichwörter vergeben, umbenennen und entfernen – in der Info-Spalte und im Kontextmenü
//! (Untermenü „Stichwörter“), für ein Foto oder die ganze Auswahl. Vorschläge kommen aus
//! allen Stichwörtern der Library (`keywords`), neue werden einfach eingetippt.
//! Geschrieben wird wie bei NSFW: XMP `dc:subject` und Tabelle `keywords` ([`App::change_keywords`]).

use eframe::egui::{self, Key, Modifiers, RichText};
use fotocore::theme::{font, space};
use fotocore::tr;

use super::App;
use crate::style as st;

/// Zustand eines Stichwort-Editors (je einer für Info-Spalte und Kontextmenü).
#[derive(Default)]
pub(super) struct KwEditor {
    /// Eingabe für neue Stichwörter (mehrere durch Komma getrennt)
    pub input: String,
    /// Gewählter Vorschlag (Pfeiltasten)
    sel: Option<usize>,
    /// Stichwort, das gerade umbenannt wird: (alt, neuer Text)
    edit: Option<(String, String)>,
    /// Eingabefeld im nächsten Frame fokussieren
    focus: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Where {
    Info,
    Menu,
}

/// Höchstens so viele Vorschläge.
const SUGGESTIONS: usize = 8;

impl App {
    fn kw_editor(&mut self, w: Where) -> &mut KwEditor {
        match w {
            Where::Info => &mut self.kw_info,
            Where::Menu => &mut self.kw_menu,
        }
    }

    /// Vorschläge zur Eingabe: erst Wortanfänge, dann enthaltene; häufige zuerst; ohne die,
    /// die schon alle `targets` tragen.
    fn kw_suggestions(&self, input: &str, targets: &[usize]) -> Vec<String> {
        let q = input.rsplit(',').next().unwrap_or("").trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let on_all = |k: &str| targets.iter().all(|&i| self.groups[i].keywords.iter().any(|x| x.eq_ignore_ascii_case(k)));
        let mut starts = Vec::new();
        let mut contains = Vec::new();
        // `all_keywords` ist nach Häufigkeit sortiert
        for (k, _) in &self.all_keywords {
            let l = k.to_lowercase();
            if on_all(k) || l.eq_ignore_ascii_case(fotocore::xmp::TO_DELETE) || fotocore::keywords::is_suppressed(&self.settings.hidden_keyword_suggestions, k) {
                continue;
            }
            if l.starts_with(&q) {
                starts.push(k.clone());
            } else if l.contains(&q) {
                contains.push(k.clone());
            }
        }
        starts.extend(contains);
        starts.truncate(SUGGESTIONS);
        starts
    }

    /// Eingegebene Stichwörter (durch Komma getrennt) in der Schreibweise der Library.
    fn kw_parse(&self, input: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for part in input.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let known = self.all_keywords.iter().find(|(k, _)| k.eq_ignore_ascii_case(part)).map(|(k, _)| k.clone());
            let k = known.unwrap_or_else(|| part.to_string());
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&k)) {
                out.push(k);
            }
        }
        out
    }

    /// Stichwort-Editor für `targets`.
    pub(super) fn keywords_ui(&mut self, ui: &mut egui::Ui, targets: &[usize], w: Where) {
        if targets.is_empty() {
            return;
        }
        let n = targets.len();
        // Stichwörter der Auswahl mit Anzahl, Reihenfolge wie gefunden
        let mut have: Vec<(String, usize)> = Vec::new();
        for &i in targets {
            for k in &self.groups[i].keywords {
                match have.iter_mut().find(|(h, _)| h.eq_ignore_ascii_case(k)) {
                    Some(h) => h.1 += 1,
                    None => have.push((k.clone(), 1)),
                }
            }
        }
        let mut ops: Vec<(String, bool)> = Vec::new();
        let mut on: Option<Vec<usize>> = None; // nur für Teilmengen (Umbenennen)

        // Vorhandene Stichwörter: Klick = umbenennen, × = entfernen, + = allen geben
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
            if have.is_empty() {
                ui.label(RichText::new(tr!("keine Stichwörter")).color(st::MUTED));
            }
            for (k, cnt) in &have {
                let editing = self.kw_editor(w).edit.as_ref().is_some_and(|(old, _)| old == k);
                if editing {
                    let ed = self.kw_editor(w);
                    let (_, text) = ed.edit.as_mut().unwrap();
                    let r = ui.add(fotocore::ui_kit::text_field(text).desired_width(110.0));
                    if !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let esc = ui.input(|i| i.key_pressed(Key::Escape));
                    if enter {
                        let new = text.trim().to_string();
                        if !new.is_empty() && new != *k {
                            // Umbenennen nur bei den Fotos, die das alte Stichwort tragen
                            ops = vec![(k.clone(), false), (new, true)];
                            on = Some(targets.iter().copied().filter(|&i| self.groups[i].keywords.iter().any(|x| x.eq_ignore_ascii_case(k))).collect());
                        }
                        self.kw_editor(w).edit = None;
                    } else if esc || r.lost_focus() {
                        self.kw_editor(w).edit = None;
                    }
                    continue;
                }
                let partial = *cnt < n;
                let label = if partial { format!("#{k} ({cnt}/{n})") } else { format!("#{k}") };
                let color = if fotocore::nsfw::is_nsfw(std::slice::from_ref(k)) { super::marks::NSFW_COLOR } else { st::TEXT };
                // Chip und Knöpfe bleiben beim Umbrechen zusammen (kein `horizontal`: das bricht
                // nie um, viele Stichwörter zögen die Info-Spalte über den Fensterrand)
                let bw = |t: &str| fotocore::ui_kit::small_button_width(ui, t) + 1.0;
                let buttons = bw("×") + if partial { bw("+") } else { 0.0 };
                let estimate = bw(&label) + buttons;
                // Bei mehreren Fotos ist der Chip länger („#… (3/12)“) und hat noch „+“: Passt
                // er nicht in die Spalte, wird er gekürzt statt die Info-Spalte zu verbreitern
                let room = (ui.max_rect().width() - buttons).max(40.0);
                let (edit, plus, minus) = fotocore::ui_kit::keep_together(ui, k.as_str(), estimate, |ui| {
                        ui.spacing_mut().item_spacing.x = 1.0;
                        let r = ui
                            .scope(|ui| {
                                ui.set_max_width(room);
                                ui.add(egui::Button::new(RichText::new(label.as_str()).color(color)).small().truncate())
                            })
                            .inner;
                        let tip = if partial { tr!("bei {cnt} von {n} Fotos – Klick: umbenennen", cnt, n) } else { tr!("Klick: umbenennen").to_string() };
                        let tip = format!("{label}\n{tip}");
                        let edit = r.on_hover_text(tip).clicked();
                        let plus = partial && ui.small_button("+").on_hover_text(tr!("„{k}“ allen {n} Fotos geben", k, n)).clicked();
                        let minus = ui
                            .small_button("×")
                            .on_hover_text(if n > 1 { tr!("„{k}“ bei allen {n} Fotos entfernen", k, n) } else { tr!("„{k}“ entfernen", k) })
                            .clicked();
                        (edit, plus, minus)
                    });
                if edit {
                    self.kw_editor(w).edit = Some((k.clone(), k.clone()));
                }
                if plus {
                    ops.push((k.clone(), true));
                }
                if minus {
                    ops.push((k.clone(), false));
                }
                ui.add_space(space::XS);
            }
        });

        // Neues Stichwort mit Vorschlägen
        let input = self.kw_editor(w).input.clone();
        let sugg = self.kw_suggestions(&input, targets);
        let ed = self.kw_editor(w);
        if ed.sel.is_some_and(|s| s >= sugg.len()) {
            ed.sel = None;
        }
        let hint = if n > 1 { tr!("Stichwort für {n} Fotos …", n) } else { tr!("Stichwort hinzufügen …").to_string() };
        let r = ui.add(fotocore::ui_kit::text_field(&mut ed.input).hint_text(hint).desired_width(f32::INFINITY));
        if ed.focus {
            r.request_focus();
            ed.focus = false;
        }
        let mut add: Vec<String> = Vec::new();
        if r.has_focus() {
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) && !sugg.is_empty() {
                    ed.sel = Some(ed.sel.map_or(0, |s| (s + 1).min(sugg.len() - 1)));
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    ed.sel = ed.sel.and_then(|s| s.checked_sub(1));
                }
                // Tab vervollständigt
                if i.consume_key(Modifiers::NONE, Key::Tab)
                    && let Some(s) = sugg.get(ed.sel.unwrap_or(0))
                {
                    let head = ed.input.rsplit_once(',').map(|(h, _)| format!("{h}, ")).unwrap_or_default();
                    ed.input = format!("{head}{s}");
                }
            });
        }
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let ed = self.kw_editor(w);
            let text = match ed.sel.and_then(|s| sugg.get(s)) {
                Some(s) => {
                    let head = ed.input.rsplit_once(',').map(|(h, _)| format!("{h}, ")).unwrap_or_default();
                    format!("{head}{s}")
                }
                None => ed.input.clone(),
            };
            add = self.kw_parse(&text);
            let ed = self.kw_editor(w);
            ed.focus = true;
        }
        if !sugg.is_empty() {
            let sel = self.kw_editor(w).sel;
            let counts: Vec<i64> = sugg.iter().map(|s| self.all_keywords.iter().find(|(k, _)| k == s).map_or(0, |(_, c)| *c)).collect();
            let mut hide: Option<String> = None;
            egui::Frame::new().fill(st::SURFACE).corner_radius(4.0).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                for (j, (s, c)) in sugg.iter().zip(counts).enumerate() {
                    let text = RichText::new(format!("{s}   ")).color(st::TEXT);
                    // × rechts daneben nimmt den Vorschlag aus der Liste (Fotos behalten das Stichwort)
                    let r = ui
                        .horizontal(|ui| {
                            let x_w = ui.spacing().interact_size.y + ui.spacing().item_spacing.x;
                            let w = (ui.available_width() - x_w).max(0.0);
                            let r = ui.add_sized(
                                [w, ui.spacing().interact_size.y],
                                // lange Stichwörter gekürzt, sonst würde die Liste die Spalte verbreitern
                                egui::Button::selectable(sel == Some(j), text).right_text(RichText::new(c.to_string()).font(st::body(font::CAPTION)).color(st::MUTED)).truncate(),
                            )
                            .on_hover_text(s.as_str());
                            if ui.small_button("×").on_hover_text(tr!("Aus den Vorschlägen entfernen (die Fotos behalten das Stichwort)")).clicked() {
                                hide = Some(s.clone());
                            }
                            r
                        })
                        .inner;
                    if r.clicked() {
                        let head = input.rsplit_once(',').map(|(h, _)| format!("{h}, ")).unwrap_or_default();
                        add = self.kw_parse(&format!("{head}{s}"));
                        self.kw_editor(w).focus = true;
                    }
                }
            });
            if let Some(k) = hide {
                fotocore::keywords::suppress(&mut self.settings.hidden_keyword_suggestions, &mut self.settings.recent_keywords, &k);
                self.settings.save();
                self.kw_editor(w).focus = true;
                self.set_status(tr!("„{k}“ wird nicht mehr vorgeschlagen", k), false);
            }
        } else if !input.trim().is_empty() && w == Where::Info {
            ui.label(RichText::new(tr!("Enter: neues Stichwort anlegen")).font(st::body(font::CAPTION)).color(st::MUTED));
        }
        if !add.is_empty() {
            ops.extend(add.into_iter().map(|k| (k, true)));
            let ed = self.kw_editor(w);
            ed.input.clear();
            ed.sel = None;
        }

        if !ops.is_empty() {
            let on = on.unwrap_or_else(|| targets.to_vec());
            let summary = ops.iter().map(|(k, a)| format!("{}{k}", if *a { "+" } else { "−" })).collect::<Vec<_>>().join(" ");
            self.change_keywords(&on, &ops);
            self.set_status(if on.len() > 1 { tr!("Stichwörter {summary} ({n} Fotos)", summary, n = on.len()) } else { tr!("Stichwörter {summary}", summary) }, false);
        }
    }
}
