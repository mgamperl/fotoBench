//! Eingabefeld für Vorlagen mit Platzhaltern (Zielordner, Dateiname) samt Assistent.
//!
//! Tippt man `{`, öffnet sich unter dem Feld eine Liste aller Platzhalter aus
//! [`crate::naming::PLACEHOLDERS`] mit kurzer Beschreibung; weitere Buchstaben filtern sie,
//! Pfeiltasten und Eingabe wählen aus. Beim Datum hilft ein kleiner Assistent mit wählbarem
//! Format und Vorschau, bei Platzhaltern, die leer sein können (Ereignis …), der optionale
//! Teil `[_{event}]`. Der fertige Platzhalter ersetzt das getippte `{…` an der Cursorstelle.
//! Der Knopf `{…}` neben dem Feld öffnet die Liste ohne Tippen.

use egui::text::{CCursor, CCursorRange};
use egui::{Color32, Id, Key, Modifiers, Order, Rect, RichText, TextStyle, Vec2};

use super::{c, text_field};
use crate::naming::{self, Arg, PLACEHOLDERS};
use crate::theme::{color, font, signal, space};
use crate::{i18n, tr};

/// Zustand der Auswahl je Feld (im egui-Speicher).
#[derive(Clone, Default)]
struct State {
    open: bool,
    /// Zeichenposition des getippten `{` (wird ersetzt); `None`: am Cursor einfügen.
    brace: Option<usize>,
    /// Cursor (Zeichen) im Feld beim letzten Zeichnen mit Fokus.
    cursor: usize,
    /// Markierte Zeile der Liste.
    sel: usize,
    /// Gewählter Platzhalter im Assistenten (Index in `PLACEHOLDERS`).
    chosen: Option<usize>,
    date_fmt: String,
    optional: bool,
    sep: String,
}

/// Byte-Position zur Zeichenposition.
fn byte_at(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map(|(i, _)| i).unwrap_or(s.len())
}

/// Getippter Filtertext hinter dem `{` (bis zum Cursor).
fn filter_text(text: &str, st: &State) -> String {
    match st.brace {
        Some(b) if st.cursor > b => text.chars().skip(b + 1).take(st.cursor - b - 1).collect(),
        _ => String::new(),
    }
}

/// Passende Platzhalter (Index) zum Filter: Name beginnt damit oder Bezeichnung enthält ihn.
fn matches(filter: &str) -> Vec<usize> {
    let f = filter.to_lowercase();
    PLACEHOLDERS
        .iter()
        .enumerate()
        .filter(|(_, p)| f.is_empty() || p.key.starts_with(&f) || i18n::t(p.label).to_lowercase().contains(&f))
        .map(|(i, _)| i)
        .collect()
}

/// Eingabefeld (Monospace) für eine Vorlage mit Platzhalter-Auswahl. `changed()` der Antwort
/// gilt auch für eingefügte Platzhalter.
pub fn placeholder_field(ui: &mut egui::Ui, id_salt: &str, text: &mut String, width: f32) -> egui::Response {
    let id = Id::unique(("placeholder-field", id_salt));
    let edit_id = id.with("edit");
    let popup_id = id.with("popup");
    let ctx = ui.ctx().clone();
    let mut st: State = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    let focused = ctx.memory(|m| m.has_focus(edit_id));

    // Tasten der Liste abfangen, bevor das Textfeld sie sieht
    let mut key_enter = false;
    if st.open && st.chosen.is_none() && focused {
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                st.sel += 1;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                st.sel = st.sel.saturating_sub(1);
            }
            key_enter = i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Tab);
        });
    }
    if st.open && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        st.open = false;
    }

    let before = text.chars().count();
    let mut out = None;
    let inner = ui.horizontal(|ui| {
        let button_w = 34.0;
        let o = text_field(text).id(edit_id).font(TextStyle::Monospace).desired_width((width - button_w - ui.spacing().item_spacing.x).max(80.0)).show(ui);
        let b = ui
            .add(egui::Button::new(RichText::new("{…}").monospace()).min_size(Vec2::new(button_w, 0.0)))
            .on_hover_text(tr!("Platzhalter einfügen (oder „{b}“ tippen)", b = '{'));
        out = Some(o);
        b
    });
    let button = inner.inner;
    let out = out.expect("Textfeld gezeichnet");
    let mut response = out.response.response.clone();
    if let Some(r) = out.cursor_range {
        st.cursor = r.primary.index.0;
    }
    // `{` getippt: Liste öffnen
    if response.changed() {
        let now = text.chars().count();
        if now == before + 1 && st.cursor > 0 && text.chars().nth(st.cursor - 1) == Some('{') {
            st = State { open: true, brace: Some(st.cursor - 1), cursor: st.cursor, ..Default::default() };
        }
    }
    if button.clicked() {
        let cursor = if focused || st.cursor > 0 { st.cursor.min(text.chars().count()) } else { text.chars().count() };
        st = State { open: !st.open, brace: None, cursor, ..Default::default() };
    }
    // Liste schließen, wenn das getippte `{…` nicht mehr passt (gelöscht, `}` getippt, Cursor weg)
    if st.open && st.chosen.is_none() {
        if let Some(b) = st.brace {
            let f = filter_text(text, &st);
            let brace_gone = text.chars().nth(b) != Some('{');
            if brace_gone || st.cursor <= b || f.contains(['}', ' ', '\\', '[', ']']) {
                st.open = false;
            }
        }
    }

    let mut insert: Option<String> = None;
    if st.open {
        let field_rect = response.rect.union(button.rect);
        let popup_w = width.clamp(380.0, 520.0);
        // Reicht der Platz unter dem Feld nicht (kleine Fenster), öffnet die Liste darüber
        let below = ctx.content_rect().bottom() - field_rect.bottom();
        let above = field_rect.top() - ctx.content_rect().top();
        let area = egui::Area::new(popup_id).order(Order::Foreground).constrain(true);
        let area = if below < 300.0 && above > below {
            area.pivot(egui::Align2::LEFT_BOTTOM).fixed_pos(field_rect.left_top() - Vec2::new(0.0, space::XS))
        } else {
            area.fixed_pos(field_rect.left_bottom() + Vec2::new(0.0, space::XS))
        };
        let area = area.show(&ctx, |ui| {
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(space::S as i8)).show(ui, |ui| {
                ui.set_width(popup_w);
                match st.chosen {
                    None => list(ui, text, &mut st, key_enter, &mut insert),
                    Some(i) => assistant(ui, i, &mut st, &mut insert),
                }
            });
        });
        // Klick außerhalb von Feld und Liste schließt
        let popup_rect: Rect = area.response.rect;
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !popup_rect.contains(p) && !field_rect.contains(p)));
        if outside {
            st.open = false;
        }
        ctx.request_repaint();
    }

    if let Some(ins) = insert {
        let len = text.chars().count();
        let (from, to) = match st.brace {
            Some(b) => (b.min(len), st.cursor.clamp(b, len)),
            None => (st.cursor.min(len), st.cursor.min(len)),
        };
        let (bf, bt) = (byte_at(text, from), byte_at(text, to));
        text.replace_range(bf..bt, &ins);
        let pos = from + ins.chars().count();
        if let Some(mut s) = egui::TextEdit::load_state(&ctx, edit_id) {
            s.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(pos))));
            s.store(&ctx, edit_id);
        }
        ctx.memory_mut(|m| m.request_focus(edit_id));
        st = State { cursor: pos, ..Default::default() };
        response.mark_changed();
    }
    ctx.data_mut(|d| d.insert_temp(id, st));
    response
}

/// Öffnet die Platzhalter-Liste eines Feldes (Screenshot-Hooks). `date`: gleich den
/// Datums-Assistenten zeigen.
pub fn open_placeholder_list(ctx: &egui::Context, id_salt: &str, date: bool) {
    let id = Id::unique(("placeholder-field", id_salt));
    let mut st: State = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    st.open = true;
    st.brace = None;
    if date {
        st.chosen = PLACEHOLDERS.iter().position(|p| p.arg == Arg::Date);
        st.date_fmt = "yyyy-mm-dd".into();
    }
    ctx.data_mut(|d| d.insert_temp(id, st));
}

/// Liste aller (passenden) Platzhalter.
fn list(ui: &mut egui::Ui, text: &str, st: &mut State, key_enter: bool, insert: &mut Option<String>) {
    let filter = filter_text(text, st);
    let found = matches(&filter);
    ui.label(RichText::new(tr!("Platzhalter wählen")).strong());
    ui.label(RichText::new(tr!("Pfeiltasten und Eingabe wählen, Esc schließt.")).size(font::SMALL).color(c(color::TEXT_MUTED)));
    ui.add_space(space::XS);
    if found.is_empty() {
        ui.label(RichText::new(tr!("Kein Platzhalter passt zu „{f}“.", f = filter)).color(c(signal::WARNING)));
        return;
    }
    st.sel = st.sel.min(found.len() - 1);
    let mut pick = None;
    // Höhe nach dem Platz im Fenster (kleine Fenster wie das Sync-Popup)
    let max_h = (ui.ctx().content_rect().height() - 140.0).clamp(120.0, 320.0);
    egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
        for (row, &i) in found.iter().enumerate() {
            let p = &PLACEHOLDERS[i];
            let selected = row == st.sel;
            let shown = match p.arg {
                Arg::Date => p.text("…"),
                Arg::None => p.text(""),
            };
            let frame = egui::Frame::new()
                .fill(if selected { c(color::SURFACE_ACTIVE) } else { Color32::TRANSPARENT })
                .corner_radius(crate::theme::radius::SMALL as u8)
                .inner_margin(egui::Margin::symmetric(space::S as i8, space::XS as i8));
            let r = frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add_sized([118.0, 0.0], egui::Label::new(RichText::new(shown).monospace().color(c(signal::INFO))).selectable(false));
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(RichText::new(i18n::t(p.label)).strong()).selectable(false));
                            ui.add(egui::Label::new(RichText::new(i18n::t(p.desc)).size(font::SMALL).color(c(color::TEXT_MUTED))).selectable(false).wrap());
                        });
                    });
                })
                .response
                .interact(egui::Sense::click());
            if r.hovered() {
                st.sel = row;
            }
            if r.clicked() {
                pick = Some(i);
            }
            if selected && key_enter {
                pick = Some(i);
            }
        }
    });
    ui.add_space(space::XS);
    ui.label(
        RichText::new(tr!("[ … ] um einen Teil: entfällt, wenn ein Platzhalter darin leer ist, z. B. [_{e}]", e = "{event}"))
            .size(font::SMALL)
            .color(c(color::TEXT_MUTED)),
    );
    if let Some(i) = pick {
        let p = &PLACEHOLDERS[i];
        if p.arg == Arg::Date || p.may_be_empty {
            // Assistent: Format bzw. optionaler Teil
            st.chosen = Some(i);
            st.date_fmt = "yyyymmdd".into();
            st.optional = p.may_be_empty;
            st.sep = "_".into();
        } else {
            *insert = Some(p.text(""));
        }
    }
}

/// Assistent für einen Platzhalter: Datumsformat oder optionaler Teil, mit Vorschau.
fn assistant(ui: &mut egui::Ui, i: usize, st: &mut State, insert: &mut Option<String>) {
    let p = &PLACEHOLDERS[i];
    ui.label(RichText::new(i18n::t(p.label)).strong());
    ui.label(RichText::new(i18n::t(p.desc)).size(font::SMALL).color(c(color::TEXT_MUTED)));
    ui.add_space(space::S);
    if p.arg == Arg::Date {
        ui.label(tr!("Format wählen:"));
        ui.add_space(space::XS);
        egui::Grid::new("placeholder-date-presets").num_columns(2).spacing([space::M, space::XS]).show(ui, |ui| {
            for (n, f) in naming::DATE_PRESETS.iter().enumerate() {
                let example = naming::example(&format!("{{date:{f}}}")).unwrap_or_default();
                let label = format!("{f}  →  {example}");
                if ui.selectable_label(st.date_fmt == *f, RichText::new(label).monospace()).clicked() {
                    st.date_fmt = f.to_string();
                }
                if n % 2 == 1 {
                    ui.end_row();
                }
            }
        });
        ui.add_space(space::S);
        ui.horizontal(|ui| {
            ui.label(tr!("Eigenes Format:"));
            ui.add(text_field(&mut st.date_fmt).font(TextStyle::Monospace).desired_width(160.0));
        });
        let tokens: Vec<String> = naming::DATE_TOKENS.iter().map(|(t, d)| format!("{t} {}", i18n::t(d))).collect();
        ui.label(RichText::new(tokens.join(" · ")).size(font::SMALL).color(c(color::TEXT_MUTED)));
    }
    if p.may_be_empty {
        ui.checkbox(&mut st.optional, tr!("Als optionalen Teil einfügen"))
            .on_hover_text(tr!("Mit [ ] umschlossen: Ist der Wert leer (z. B. kein Ereignis), entfällt der ganze Teil samt Trennzeichen."));
        if st.optional {
            ui.horizontal(|ui| {
                ui.label(tr!("Trennzeichen davor:"));
                ui.add(text_field(&mut st.sep).font(TextStyle::Monospace).desired_width(50.0));
            });
        }
    }
    let fmt: String = st.date_fmt.chars().filter(|c| !matches!(c, '{' | '}' | '[' | ']' | ':')).collect();
    let core = p.text(if fmt.is_empty() { "yyyymmdd" } else { &fmt });
    let sep: String = st.sep.chars().filter(|c| !matches!(c, '{' | '}' | '[' | ']')).collect();
    let result = if p.may_be_empty && st.optional { format!("[{sep}{core}]") } else { core };
    ui.add_space(space::S);
    ui.horizontal(|ui| {
        ui.label(tr!("Ergebnis:"));
        ui.label(RichText::new(&result).monospace().color(c(signal::INFO)));
        let example = naming::example(&result).unwrap_or_default();
        // Pfeil in Monospace: nicht jede Oberflächenschrift hat „→“
        ui.label(RichText::new("→").monospace());
        ui.label(RichText::new(if example.is_empty() { tr!("(leer)").to_string() } else { example }).monospace());
    });
    if p.may_be_empty && st.optional {
        ui.label(RichText::new(tr!("Ohne Wert entfällt der Teil ganz.")).size(font::SMALL).color(c(color::TEXT_MUTED)));
    }
    ui.add_space(space::S);
    ui.horizontal(|ui| {
        let b = egui::Button::new(RichText::new(tr!("Einfügen")).strong().color(Color32::WHITE)).fill(c(signal::INFO));
        if ui.add(b).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
            *insert = Some(result.clone());
        }
        if ui.button(tr!("Zurück")).clicked() {
            st.chosen = None;
        }
    });
}

/// Tabelle aller Platzhalter, nach Gruppen: Platzhalter, Bedeutung, Beispiel (mit den
/// Beispielwerten aus [`naming::sample_meta`]), darunter Datumsformat und Tipps.
pub fn placeholder_table(ui: &mut egui::Ui, id_salt: &str) {
    let muted = c(color::TEXT_MUTED);
    let total = ui.available_width();
    let (key_w, ex_w) = (165.0, 200.0);
    let desc_w = (total - key_w - ex_w - 3.0 * space::M).max(220.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::M;
        for (text, w) in [(tr!("Platzhalter"), key_w), (tr!("Bedeutung"), desc_w), (tr!("Beispiel"), ex_w)] {
            ui.allocate_ui(Vec2::new(w, 0.0), |ui| {
                ui.set_min_width(w);
                ui.label(RichText::new(text).size(font::SMALL).color(muted));
            });
        }
    });
    ui.separator();
    let mut group = None;
    for (i, p) in PLACEHOLDERS.iter().enumerate() {
        if group != Some(p.group) {
            if group.is_some() {
                ui.add_space(space::S);
            }
            group = Some(p.group);
            ui.label(RichText::new(p.group.label()).strong());
            ui.add_space(space::XS);
        }
        // Eine Zeile je Platzhalter, Spalten mit festen Breiten (Gruppen fluchten untereinander)
        let text = naming::sample_text(p);
        let example = naming::example(&text).unwrap_or_default();
        ui.push_id((id_salt, i), |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::M;
                ui.allocate_ui(Vec2::new(key_w, 0.0), |ui| {
                    ui.set_min_width(key_w);
                    ui.label(RichText::new(&text).monospace());
                });
                ui.allocate_ui(Vec2::new(desc_w, 0.0), |ui| {
                    ui.set_min_width(desc_w);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(egui::Label::new(RichText::new(i18n::t(p.label))).wrap());
                        ui.add(egui::Label::new(RichText::new(i18n::t(p.desc)).size(font::SMALL).color(muted)).wrap());
                    });
                });
                ui.allocate_ui(Vec2::new(ex_w, 0.0), |ui| {
                    let ex = if example.is_empty() { "–".to_string() } else { example };
                    ui.add(egui::Label::new(RichText::new(ex).monospace().color(muted)).truncate());
                });
            });
        });
        ui.add_space(space::XS);
    }
    ui.add_space(space::S);
    ui.label(RichText::new(naming::placeholder_notes()).size(font::SMALL).color(muted));
}

/// Eingabe „Aus Originalnamen entfernen“: reguläre Ausdrücke, einer pro Zeile, darunter je
/// Zeile, was das Muster tut (Vorgaben mit Erklärung, eigene Muster, Fehler), ein Beispiel
/// und „Standard wiederherstellen“. Gibt `true` zurück, wenn sich der Text geändert hat.
pub fn remove_patterns_editor(ui: &mut egui::Ui, text: &mut String, width: f32) -> bool {
    let muted = c(color::TEXT_MUTED);
    let mut changed = ui
        .add(super::text_area(text).font(TextStyle::Monospace).desired_rows(4).desired_width(width))
        .on_hover_text(tr!("Reguläre Ausdrücke, einer pro Zeile. Was sie treffen, fehlt in {name}; {orig} bleibt unverändert.", name = "{name}", orig = "{orig}"))
        .changed();
    let lines: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
    ui.add_space(space::XS);
    for (i, line) in lines.iter().enumerate() {
        ui.push_id(("pattern", i), |ui| {
            ui.horizontal_top(|ui| {
                ui.allocate_ui(Vec2::new(90.0, 0.0), |ui| {
                    ui.set_min_width(90.0);
                    ui.label(RichText::new(line).monospace());
                });
                let (msg, col) = match (naming::pattern_explanation(line), regex::Regex::new(line)) {
                    (Some(d), _) => (d.to_string(), muted),
                    (None, Ok(_)) => (tr!("Eigenes Muster: entfernt jeden Treffer aus dem Namen.").to_string(), muted),
                    (None, Err(e)) => (tr!("Ungültig: {e}", e = e.to_string().lines().last().unwrap_or_default()), c(signal::REJECT)),
                };
                ui.add(egui::Label::new(RichText::new(msg).size(font::SMALL).color(col)).wrap());
            });
        });
    }
    if lines.is_empty() {
        ui.label(RichText::new(tr!("Keine Muster: {name} ist der unveränderte Originalname.", name = "{name}")).size(font::SMALL).color(muted));
    }
    ui.add_space(space::XS);
    ui.horizontal_wrapped(|ui| {
        if let Ok(pats) = naming::compile_patterns(&lines) {
            let sample = "20261206_215934_DSCF 0064 (1)";
            ui.label(RichText::new(tr!("Beispiel:")).size(font::SMALL).color(muted));
            ui.label(RichText::new(format!("{sample} » {}", naming::clean_name(sample, &pats))).monospace().size(font::SMALL));
        }
        let defaults = naming::default_remove_patterns();
        if ui
            .add_enabled(lines != defaults, egui::Button::new(tr!("Standard wiederherstellen")))
            .on_hover_text(tr!("Die vier Vorgabe-Muster wieder eintragen."))
            .clicked()
        {
            *text = defaults.join("\n");
            changed = true;
        }
    });
    changed
}
