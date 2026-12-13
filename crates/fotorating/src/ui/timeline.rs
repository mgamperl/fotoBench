//! Zeitstrahl: ein Balken je Monat (Höhe = Zahl der Aufnahmen), Jahreszahlen darunter.
//! Klick auf einen Balken wählt diesen Monat, Ziehen mit der Maus einen Zeitraum; das Ergebnis
//! (`JJJJ-MM` bis `JJJJ-MM`) übernimmt der Aufrufer als Datumsfilter. Gemeinsam genutzt von der
//! Library-Statistik und dem Datumsfilter der Suchleiste.

use eframe::egui::{self, Sense, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::tr;

use crate::style as st;

/// Monat unter der x-Position (`left`/`width`: Fläche des Zeitstrahls, `n` Monate).
pub(super) fn index_at(x: f32, left: f32, width: f32, n: usize) -> usize {
    if n == 0 || width <= 0.0 {
        return 0;
    }
    (((x - left) / width * n as f32).floor().max(0.0) as usize).min(n - 1)
}

/// Gewählter Bereich als Indizes in `months` (lückenlose Reihe `JJJJ-MM`) zu einem Datumsfilter
/// `from`/`to` (`2025`, `2025-12`, `2025-12-24`; leer = offen). `None` ohne Filter oder wenn
/// der Bereich ganz außerhalb liegt.
pub(super) fn selection(months: &[(String, i64)], from: &str, to: &str) -> Option<(usize, usize)> {
    let (first, last) = (months.first()?, months.last()?);
    let a = fotocore::stats::month_of(from, false);
    let b = fotocore::stats::month_of(to, true);
    if a.is_none() && b.is_none() {
        return None;
    }
    let a = a.unwrap_or_else(|| first.0.clone());
    let b = b.unwrap_or_else(|| last.0.clone());
    if a > b || b < first.0 || a > last.0 {
        return None;
    }
    let lo = months.iter().position(|(m, _)| *m >= a).unwrap_or(0);
    let hi = months.iter().rposition(|(m, _)| *m <= b).unwrap_or(months.len() - 1);
    (lo <= hi).then_some((lo, hi))
}

/// Fläche der Balken des Zeitstrahls `id_salt` im letzten Frame (für Screenshot-Hooks, die
/// darüber ziehen).
pub(super) fn last_rect(ctx: &egui::Context, id_salt: &str) -> Option<egui::Rect> {
    ctx.data(|d| d.get_temp(rect_id(id_salt)))
}

fn rect_id(id_salt: &str) -> egui::Id {
    egui::Id::unique(("zeitstrahl-fläche", id_salt))
}

/// „März 2025“
fn month_label(m: &str) -> String {
    match (m.get(0..4), m.get(5..7).and_then(|x| x.parse::<u32>().ok())) {
        (Some(y), Some(mo)) => format!("{} {y}", fotocore::i18n::month_name(mo)),
        _ => m.to_string(),
    }
}

/// Zeitstrahl zeichnen. `months`: lückenlose Reihe (`fotocore::stats::month_series`),
/// `selected`: aktuell gefilterter Bereich (Indizes). Gibt den neu gewählten Zeitraum zurück
/// (`JJJJ-MM`, `JJJJ-MM`), sobald ein Klick oder Ziehen endet.
pub(super) fn timeline(ui: &mut egui::Ui, id_salt: &str, months: &[(String, i64)], selected: Option<(usize, usize)>, height: f32) -> Option<(String, String)> {
    if months.is_empty() {
        ui.label(egui::RichText::new(tr!("keine Aufnahmen mit Datum")).color(st::MUTED));
        return None;
    }
    let n = months.len();
    let label_h = font::SMALL + space::XS;
    let width = ui.available_width().max(60.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height + label_h), Sense::click_and_drag());
    let bars = egui::Rect::from_min_size(rect.min, Vec2::new(width, height));
    ui.ctx().data_mut(|d| d.insert_temp(rect_id(id_salt), bars));
    let at = |x: f32| index_at(x, bars.left(), bars.width(), n);
    let drag_id = ui.make_persistent_id(("zeitstrahl-ziehen", id_salt));

    // Ziehen: Startmonat merken, solange gezogen wird, den Bereich als Vorschau zeigen
    if resp.drag_started()
        && let Some(p) = ui.input(|i| i.pointer.press_origin())
    {
        ui.data_mut(|d| d.insert_temp(drag_id, at(p.x)));
    }
    let start: Option<usize> = ui.data(|d| d.get_temp(drag_id));
    let current = resp.interact_pointer_pos().or(resp.hover_pos()).map(|p| at(p.x));
    let dragging = match (start, current) {
        (Some(a), Some(b)) if resp.dragged() || resp.drag_stopped() => Some((a.min(b), a.max(b))),
        _ => None,
    };
    let mut picked = None;
    if resp.drag_stopped() {
        picked = dragging;
        ui.data_mut(|d| d.remove::<usize>(drag_id));
    } else if resp.clicked() {
        picked = current.map(|i| (i, i));
    }
    let shown = dragging.or(selected);

    let p = ui.painter_at(rect.expand(1.0));
    let slot = bars.width() / n as f32;
    if let Some((a, b)) = shown {
        let sel = egui::Rect::from_min_max(egui::pos2(bars.left() + a as f32 * slot, bars.top()), egui::pos2(bars.left() + (b + 1) as f32 * slot, bars.bottom()));
        p.rect_filled(sel, radius::SMALL, st::accent_alpha(40));
    }
    let max = months.iter().map(|m| m.1).max().unwrap_or(1).max(1) as f32;
    let gap = if slot >= 4.0 { slot * 0.15 } else { 0.0 };
    for (i, (_, count)) in months.iter().enumerate() {
        if *count <= 0 {
            continue;
        }
        let h = (*count as f32 / max * height).max(2.0);
        let x0 = bars.left() + i as f32 * slot;
        let bar = egui::Rect::from_min_max(egui::pos2(x0 + gap, bars.bottom() - h), egui::pos2((x0 + slot - gap).max(x0 + gap + 1.0), bars.bottom()));
        let inside = shown.is_none_or(|(a, b)| (a..=b).contains(&i));
        p.rect_filled(bar, if slot >= 4.0 { radius::SMALL } else { 0.0 }, if inside { st::ACCENT } else { st::accent_alpha(90) });
    }
    // Jahreszahlen an den Januar-Monaten, so dicht, wie Platz ist
    let year_w = 34.0;
    let mut last_label = f32::NEG_INFINITY;
    for (i, (m, _)) in months.iter().enumerate() {
        if i != 0 && !m.ends_with("-01") {
            continue;
        }
        let x = bars.left() + i as f32 * slot;
        p.line_segment([egui::pos2(x, bars.bottom()), egui::pos2(x, bars.bottom() + space::XS / 2.0)], egui::Stroke::new(1.0, st::BORDER));
        if x - last_label >= year_w && x + year_w * 0.5 <= rect.right() + year_w * 0.5 {
            p.text(egui::pos2(x + 1.0, bars.bottom() + space::XS / 2.0), egui::Align2::LEFT_TOP, &m[..4.min(m.len())], st::body(font::SMALL), st::MUTED);
            last_label = x;
        }
    }

    let tip = match (dragging, current) {
        (Some((a, b)), _) if a != b => tr!("{from} bis {to} – loslassen zum Filtern", from = month_label(&months[a].0), to = month_label(&months[b].0)),
        (_, Some(i)) => tr!(
            "{month}: {n} Aufnahmen – klicken filtert diesen Monat, Ziehen wählt einen Zeitraum",
            month = month_label(&months[i].0),
            n = fotocore::count_text(months[i].1.max(0) as u64)
        ),
        _ => String::new(),
    };
    if !tip.is_empty() {
        resp.on_hover_text_at_pointer(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    picked.map(|(a, b)| (months[a].0.clone(), months[b].0.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> Vec<(String, i64)> {
        ["2024-11", "2024-12", "2025-01", "2025-02"].iter().map(|m| (m.to_string(), 1)).collect()
    }

    #[test]
    fn index_from_position() {
        assert_eq!(index_at(0.0, 10.0, 100.0, 4), 0, "links außerhalb");
        assert_eq!(index_at(34.0, 10.0, 100.0, 4), 0);
        assert_eq!(index_at(36.0, 10.0, 100.0, 4), 1);
        assert_eq!(index_at(109.0, 10.0, 100.0, 4), 3);
        assert_eq!(index_at(500.0, 10.0, 100.0, 4), 3, "rechts außerhalb");
        assert_eq!(index_at(50.0, 10.0, 100.0, 0), 0);
    }

    #[test]
    fn selection_from_date_filter() {
        let s = series();
        assert_eq!(selection(&s, "", ""), None);
        assert_eq!(selection(&s, "2024-12", "2025-01"), Some((1, 2)));
        assert_eq!(selection(&s, "2025", ""), Some((2, 3)), "Jahr allein: ab Januar, offen bis zum Ende");
        assert_eq!(selection(&s, "", "2024"), Some((0, 1)), "bis Dezember");
        assert_eq!(selection(&s, "2024-12-24", "2024-12-31"), Some((1, 1)), "Tage: ihr Monat");
        assert_eq!(selection(&s, "2030", ""), None, "ganz außerhalb");
        assert_eq!(selection(&s, "2020", "2030"), Some((0, 3)));
    }
}
