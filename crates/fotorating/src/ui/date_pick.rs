//! Datumsauswahl für den Datumsfilter der Suche: ein Knopf mit dem gewählten Zeitpunkt,
//! darunter ein Aufklapper mit Jahr (Pfeile), zwölf Monaten und dem Kalender des Monats.
//! Ergebnis ist derselbe Text wie beim Eintippen: `JJJJ` (ganzes Jahr), `JJJJ-MM` (Monat)
//! oder `JJJJ-MM-TT` (Tag) – die Suche liest ihn jeweils einschließlich.

use chrono::{Datelike, NaiveDate};
use eframe::egui::{self, RichText};
use fotocore::theme::space;
use fotocore::tr;

use crate::style as st;

/// Zerlegt `JJJJ[-MM[-TT]]` (ungültige Teile fallen weg).
pub(super) fn parse(v: &str) -> (Option<i32>, Option<u32>, Option<u32>) {
    let mut it = v.trim().split('-');
    let y = it.next().and_then(|s| s.parse::<i32>().ok()).filter(|y| (1800..=9999).contains(y));
    let m = y.and(it.next()).and_then(|s| s.parse::<u32>().ok()).filter(|m| (1..=12).contains(m));
    let d = m.and(it.next()).and_then(|s| s.parse::<u32>().ok()).filter(|d| (1..=31).contains(d));
    (y, m, d)
}

/// Anzeige im Knopf: „2025“, „12.2025“, „24.12.2025“; sonst der Text, wie er ist.
pub(super) fn display(v: &str) -> String {
    match parse(v) {
        (Some(y), Some(m), Some(d)) => format!("{d:02}.{m:02}.{y}"),
        (Some(y), Some(m), None) => format!("{m:02}.{y}"),
        (Some(y), None, None) => y.to_string(),
        _ => v.trim().to_string(),
    }
}

/// Tage eines Monats.
pub(super) fn days_in_month(y: i32, m: u32) -> u32 {
    let next = if m == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, m + 1, 1) };
    next.and_then(|n| n.pred_opt()).map_or(31, |d| d.day())
}

fn month_short(m: u32) -> &'static str {
    match m {
        1 => tr!("Jan"),
        2 => tr!("Feb"),
        3 => tr!("Mär"),
        4 => tr!("Apr"),
        5 => tr!("Mai"),
        6 => tr!("Jun"),
        7 => tr!("Jul"),
        8 => tr!("Aug"),
        9 => tr!("Sep"),
        10 => tr!("Okt"),
        11 => tr!("Nov"),
        _ => tr!("Dez"),
    }
}

/// Knopf mit Aufklapper. `placeholder` steht im leeren Knopf („von …“). Liefert `true`,
/// wenn sich `value` geändert hat.
pub(super) fn date_picker(ui: &mut egui::Ui, id: &str, value: &mut String, placeholder: &str, tip: &str) -> bool {
    let before = value.clone();
    let shown = if value.trim().is_empty() { RichText::new(placeholder).color(st::MUTED) } else { RichText::new(display(value)) };
    let resp = ui.add(egui::Button::new(shown).min_size(egui::vec2(96.0, 0.0))).on_hover_text(tip);
    // Angezeigter Monat im Aufklapper (Jahr, Monat); beim Öffnen aus dem Wert bzw. heute
    let view_id = egui::Id::unique(("date-pick-view", id));
    if resp.clicked() {
        let today = chrono::Local::now().date_naive();
        let (y, m, _) = parse(value);
        let view = (y.unwrap_or(today.year()), m.unwrap_or(if y.is_some() { 0 } else { today.month() }));
        ui.data_mut(|d| d.insert_temp(view_id, view));
    }
    egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
            let (mut vy, mut vm): (i32, u32) = ui.data(|d| d.get_temp(view_id)).unwrap_or((chrono::Local::now().year(), 0));
            let (sy, sm, sd) = parse(value);
            // Jahr
            ui.horizontal(|ui| {
                if ui.button("<").on_hover_text(tr!("Jahr zurück")).clicked() {
                    vy -= 1;
                }
                ui.label(RichText::new(vy.to_string()).font(st::semibold(fotocore::theme::font::BODY)).color(st::TEXT));
                if ui.button(">").on_hover_text(tr!("Jahr vor")).clicked() {
                    vy += 1;
                }
                ui.add_space(space::S);
                let whole = sy == Some(vy) && sm.is_none();
                if ui.selectable_label(whole, tr!("ganzes Jahr")).on_hover_text(tr!("Alle Fotos des Jahres {y}", y = vy)).clicked() {
                    *value = vy.to_string();
                    ui.close();
                }
            });
            // Monate
            egui::Grid::new(("date-pick-months", id)).spacing([space::XS, space::XS]).show(ui, |ui| {
                for m in 1..=12u32 {
                    let sel = sy == Some(vy) && sm == Some(m);
                    let r = ui.add(egui::Button::selectable(sel || vm == m, month_short(m)).min_size(egui::vec2(44.0, 0.0)));
                    if r.on_hover_text(tr!("Ganzen Monat wählen; danach optional einen Tag")).clicked() {
                        *value = format!("{vy}-{m:02}");
                        vm = m;
                    }
                    if m % 4 == 0 {
                        ui.end_row();
                    }
                }
            });
            // Tage des angezeigten Monats (Wochen ab Montag)
            if (1..=12).contains(&vm) {
                ui.separator();
                egui::Grid::new(("date-pick-days", id)).spacing([space::XS, space::XS]).show(ui, |ui| {
                    for w in [tr!("Mo"), tr!("Di"), tr!("Mi"), tr!("Do"), tr!("Fr"), tr!("Sa"), tr!("So")] {
                        ui.label(RichText::new(w).color(st::MUTED));
                    }
                    ui.end_row();
                    let first = NaiveDate::from_ymd_opt(vy, vm, 1).map_or(0, |d| d.weekday().num_days_from_monday());
                    for _ in 0..first {
                        ui.label("");
                    }
                    for d in 1..=days_in_month(vy, vm) {
                        let sel = sy == Some(vy) && sm == Some(vm) && sd == Some(d);
                        if ui.add(egui::Button::selectable(sel, d.to_string()).min_size(egui::vec2(28.0, 0.0))).clicked() {
                            *value = format!("{vy}-{vm:02}-{d:02}");
                            ui.close();
                        }
                        if (first + d) % 7 == 0 {
                            ui.end_row();
                        }
                    }
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.add(fotocore::ui_kit::text_field(value).hint_text(tr!("JJJJ-MM-TT")).desired_width(110.0))
                    .on_hover_text(tr!("Auch eintippen: Jahr (2025), Monat (2025-12) oder Tag (2025-12-24)"));
                if ui.add_enabled(!value.is_empty(), egui::Button::new(tr!("Leeren"))).clicked() {
                    value.clear();
                    ui.close();
                }
            });
            ui.data_mut(|d| d.insert_temp(view_id, (vy, vm)));
        });
    *value != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_display() {
        assert_eq!(parse("2025"), (Some(2025), None, None));
        assert_eq!(parse("2025-12"), (Some(2025), Some(12), None));
        assert_eq!(parse(" 2025-12-24 "), (Some(2025), Some(12), Some(24)));
        assert_eq!(parse("2025-13-01"), (Some(2025), None, None));
        assert_eq!(parse("abc"), (None, None, None));
        assert_eq!(display("2025-12-24"), "24.12.2025");
        assert_eq!(display("2025-03"), "03.2025");
        assert_eq!(display("2025"), "2025");
        assert_eq!(display("xyz"), "xyz");
    }

    #[test]
    fn month_lengths() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2025, 12), 31);
        assert_eq!(days_in_month(2025, 4), 30);
    }
}
