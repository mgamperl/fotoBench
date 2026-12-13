//! Zeitstrahl: ein Balken je Monat bzw. Woche (Höhe = Zahl der Aufnahmen), Jahreszahlen darunter.
//! Klick auf einen Balken wählt diesen Zeitraum, Ziehen mit der Maus einen längeren; das Ergebnis
//! übernimmt der Aufrufer als Datumsfilter (`JJJJ-MM` bei Monaten, `JJJJ-MM-TT` bei Wochen).
//! Gemeinsam genutzt von der Library-Statistik ([`timeline`], nur Monate) und dem Datumsfilter
//! der Suchleiste ([`timeline_zoom`]): dort zoomt Strg+Mausrad hinein, ab einer gewissen Breite
//! zeigt der Zeitstrahl Wochen statt Monate; Mausrad und Scrollbalken verschieben den Ausschnitt.

use chrono::{Datelike, NaiveDate};
use eframe::egui::{self, Sense, Vec2};
use fotocore::theme::{font, radius, space};
use fotocore::tr;

use crate::style as st;

/// Einheit eines Balkens. Schlüssel: Monat `JJJJ-MM`, Woche: ihr Montag `JJJJ-MM-TT`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Unit {
    Month,
    Week,
}

/// Ab dieser Breite eines Monatsbalkens (Punkte) zeigt der zoombare Zeitstrahl Wochen.
const WEEK_FROM_MONTH_W: f32 = 48.0;
/// Größte Breite eines Wochenbalkens; begrenzt das Hineinzoomen.
const MAX_WEEK_W: f32 = 40.0;

/// Balken unter der x-Position (`left`/`width`: Fläche des Zeitstrahls, `n` Balken).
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

/// Sonntag zur Woche mit Montag `monday` (`JJJJ-MM-TT`).
fn week_end(monday: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(monday, "%Y-%m-%d").ok()?.checked_add_days(chrono::Days::new(6))
}

/// Wie [`selection`], aber für eine Wochenreihe: alle Wochen, die den Zeitraum berühren.
pub(super) fn week_selection(weeks: &[(String, i64)], from: &str, to: &str) -> Option<(usize, usize)> {
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty() && to.is_empty() {
        return None;
    }
    // Teilangaben als Textgrenzen: „2025“ ab „2025-01-01“ bzw. bis „2025-99-99“
    let a = match from.len() {
        0 => String::new(),
        4 => format!("{from}-01-01"),
        7 => format!("{from}-01"),
        _ => from.to_string(),
    };
    let b = match to.len() {
        0 => "9999-99-99".to_string(),
        4 => format!("{to}-99-99"),
        7 => format!("{to}-99"),
        _ => to.to_string(),
    };
    let touches = |(m, _): &(String, i64)| *m <= b && week_end(m).is_some_and(|e| e.format("%Y-%m-%d").to_string() >= a);
    let lo = weeks.iter().position(touches)?;
    let hi = weeks.iter().rposition(touches)?;
    Some((lo, hi))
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

/// „KW 12/2025 (17.03.–23.03.)“
fn week_label(monday: &str) -> String {
    match (NaiveDate::parse_from_str(monday, "%Y-%m-%d").ok(), week_end(monday)) {
        (Some(a), Some(b)) => {
            let w = a.iso_week();
            tr!("KW {week}/{year} ({from}–{to})", week = w.week(), year = w.year(), from = a.format("%d.%m.").to_string(), to = b.format("%d.%m.").to_string())
        }
        _ => monday.to_string(),
    }
}

fn slot_label(unit: Unit, key: &str) -> String {
    match unit {
        Unit::Month => month_label(key),
        Unit::Week => week_label(key),
    }
}

/// Datumsfilter (von, bis) zu den Balken `a..=b`.
fn range_of(unit: Unit, slots: &[(String, i64)], a: usize, b: usize) -> (String, String) {
    match unit {
        Unit::Month => (slots[a].0.clone(), slots[b].0.clone()),
        Unit::Week => (slots[a].0.clone(), week_end(&slots[b].0).map_or_else(|| slots[b].0.clone(), |e| e.format("%Y-%m-%d").to_string())),
    }
}

/// Zeitstrahl über die verfügbare Breite (nur Monate). `months`: lückenlose Reihe
/// (`fotocore::stats::month_series`), `selected`: aktuell gefilterter Bereich (Indizes). Gibt
/// den neu gewählten Zeitraum zurück (`JJJJ-MM`, `JJJJ-MM`), sobald ein Klick oder Ziehen endet.
pub(super) fn timeline(ui: &mut egui::Ui, id_salt: &str, months: &[(String, i64)], selected: Option<(usize, usize)>, height: f32) -> Option<(String, String)> {
    if months.is_empty() {
        ui.label(egui::RichText::new(tr!("keine Aufnahmen mit Datum")).color(st::MUTED));
        return None;
    }
    let width = ui.available_width().max(60.0);
    let hint = tr!("klicken filtert diesen Monat, Ziehen wählt einen Zeitraum");
    draw(ui, id_salt, months, Unit::Month, selected, height, width, hint).map(|(a, b)| range_of(Unit::Month, months, a, b))
}

/// Zoombarer Zeitstrahl der Suche: `months` und `weeks` sind lückenlose Reihen über denselben
/// Zeitraum. Strg+Mausrad über dem Zeitstrahl zoomt um die Mausposition; ist ein Monat breit
/// genug, zeigt er Wochen. Gezoomt erscheint darunter ein Scrollbalken.
pub(super) fn timeline_zoom(ui: &mut egui::Ui, id_salt: &str, months: &[(String, i64)], weeks: &[(String, i64)], from: &str, to: &str, height: f32) -> Option<(String, String)> {
    if months.is_empty() {
        ui.label(egui::RichText::new(tr!("keine Aufnahmen mit Datum")).color(st::MUTED));
        return None;
    }
    let view_w = ui.available_width().max(60.0);
    let zoom_id = egui::Id::unique(("zeitstrahl-zoom", id_salt));
    let off_id = egui::Id::unique(("zeitstrahl-versatz", id_salt));
    let (mut zoom, offset): (f32, f32) = ui.data(|d| (d.get_temp(zoom_id).unwrap_or(1.0), d.get_temp(off_id).unwrap_or(0.0)));
    let max_zoom = (MAX_WEEK_W * weeks.len().max(1) as f32 / view_w).max(1.0);
    zoom = zoom.clamp(1.0, max_zoom);

    // Strg+Mausrad (egui meldet es als Zoom) über dem sichtbaren Ausschnitt
    let label_h = font::SMALL + space::XS;
    let view = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(view_w, height + label_h));
    let mut new_offset = None;
    if let Some(pos) = ui.ctx().pointer_hover_pos().filter(|p| view.contains(*p) && ui.is_enabled()) {
        let delta = ui.input(|i| i.zoom_delta());
        if delta != 1.0 {
            let z = (zoom * delta).clamp(1.0, max_zoom);
            // Datum unter der Maus bleibt an seiner Stelle
            let px = pos.x - view.left();
            let o = ((offset + px) * z / zoom - px).clamp(0.0, (view_w * z - view_w).max(0.0));
            zoom = z;
            new_offset = Some(o);
        }
    }
    let content_w = view_w * zoom;
    let (unit, slots) = if content_w / months.len() as f32 >= WEEK_FROM_MONTH_W && !weeks.is_empty() { (Unit::Week, weeks) } else { (Unit::Month, months) };
    let selected = match unit {
        Unit::Month => selection(months, from, to),
        Unit::Week => week_selection(weeks, from, to),
    };
    let hint = match unit {
        Unit::Month => tr!("klicken filtert diesen Monat, Ziehen wählt einen Zeitraum, Strg+Mausrad zoomt"),
        Unit::Week => tr!("klicken filtert diese Woche, Ziehen wählt einen Zeitraum, Strg+Mausrad zoomt"),
    };

    let mut picked = None;
    let out = ui
        .scope(|ui| {
            // fester Scrollbalken unter dem Zeitstrahl statt eines eingeblendeten über den Balken
            ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
            // normales Mausrad (senkrecht) schiebt den Zeitstrahl zur Seite, nicht nur Umschalt+Rad
            ui.style_mut().always_scroll_the_only_direction = true;
            let mut area = egui::ScrollArea::horizontal()
                .id_salt(("zeitstrahl-scroll", id_salt))
                .auto_shrink([false, true])
                .scroll_source(egui::scroll_area::ScrollSource { scroll_bar: true, drag: egui::scroll_area::DragScroll::Never, mouse_wheel: true });
            if zoom > 1.0 {
                area = area.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
            }
            if let Some(o) = new_offset {
                area = area.horizontal_scroll_offset(o);
            }
            area.show(ui, |ui| {
                picked = draw(ui, id_salt, slots, unit, selected, height, content_w, hint);
            })
        })
        .inner;
    ui.data_mut(|d| {
        d.insert_temp(zoom_id, zoom);
        d.insert_temp(off_id, out.state.clamped_offset().x);
    });
    picked.map(|(a, b)| range_of(unit, slots, a, b))
}

/// Balken zeichnen und Klick/Ziehen auswerten; liefert die gewählten Indizes.
#[allow(clippy::too_many_arguments)]
fn draw(ui: &mut egui::Ui, id_salt: &str, slots: &[(String, i64)], unit: Unit, selected: Option<(usize, usize)>, height: f32, width: f32, hint: &str) -> Option<(usize, usize)> {
    let n = slots.len();
    let label_h = font::SMALL + space::XS;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height + label_h), Sense::click_and_drag());
    let bars = egui::Rect::from_min_size(rect.min, Vec2::new(width, height));
    ui.ctx().data_mut(|d| d.insert_temp(rect_id(id_salt), bars));
    let at = |x: f32| index_at(x, bars.left(), bars.width(), n);
    // Beim Wechsel Monate ↔ Wochen gilt ein laufendes Ziehen nicht mehr
    let drag_id = ui.make_persistent_id(("zeitstrahl-ziehen", id_salt, unit == Unit::Week));

    // Ziehen: Startbalken merken, solange gezogen wird, den Bereich als Vorschau zeigen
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

    // Nur den sichtbaren Teil zeichnen (gezoomt sind es Tausende Wochen)
    let clip = ui.clip_rect();
    let p = ui.painter_at(rect.expand(1.0));
    let slot = bars.width() / n as f32;
    let first = index_at(clip.left() - slot, bars.left(), bars.width(), n);
    let last = index_at(clip.right() + slot, bars.left(), bars.width(), n);
    if let Some((a, b)) = shown {
        let sel = egui::Rect::from_min_max(egui::pos2(bars.left() + a as f32 * slot, bars.top()), egui::pos2(bars.left() + (b + 1) as f32 * slot, bars.bottom()));
        p.rect_filled(sel, radius::SMALL, st::accent_alpha(40));
    }
    let max = slots.iter().map(|m| m.1).max().unwrap_or(1).max(1) as f32;
    let gap = if slot >= 4.0 { slot * 0.15 } else { 0.0 };
    for (i, (_, count)) in slots.iter().enumerate().take(last + 1).skip(first) {
        if *count <= 0 {
            continue;
        }
        let h = (*count as f32 / max * height).max(2.0);
        let x0 = bars.left() + i as f32 * slot;
        let bar = egui::Rect::from_min_max(egui::pos2(x0 + gap, bars.bottom() - h), egui::pos2((x0 + slot - gap).max(x0 + gap + 1.0), bars.bottom()));
        let inside = shown.is_none_or(|(a, b)| (a..=b).contains(&i));
        p.rect_filled(bar, if slot >= 4.0 { radius::SMALL } else { 0.0 }, if inside { st::ACCENT } else { st::accent_alpha(90) });
    }
    // Beschriftung: Jahreszahl am Jahresanfang; ist Platz, auch die Monate
    let year_w: f32 = 34.0;
    let month_w = slot * if unit == Unit::Month { 1.0 } else { 4.3 };
    let show_months = month_w >= 30.0;
    let mut last_label = f32::NEG_INFINITY;
    for i in first..=last {
        let key = &slots[i].0;
        let prev = i.checked_sub(1).map(|j| slots[j].0.as_str());
        let (y, m) = (key.get(0..4).unwrap_or(""), key.get(5..7).unwrap_or(""));
        let new_year = prev.is_none_or(|p| p.get(0..4) != Some(y));
        let new_month = prev.is_none_or(|p| p.get(5..7) != Some(m));
        if !(new_year || (show_months && new_month)) {
            continue;
        }
        let x = bars.left() + i as f32 * slot;
        p.line_segment([egui::pos2(x, bars.bottom()), egui::pos2(x, bars.bottom() + space::XS / 2.0)], egui::Stroke::new(1.0, st::BORDER));
        let text = if new_year {
            y.to_string()
        } else {
            m.parse::<u32>().map_or_else(|_| m.to_string(), |mo| fotocore::i18n::month_name(mo).chars().take(3).collect())
        };
        if x - last_label >= year_w.min(month_w) {
            let col = if new_year { st::TEXT } else { st::MUTED };
            p.text(egui::pos2(x + 1.0, bars.bottom() + space::XS / 2.0), egui::Align2::LEFT_TOP, text, st::body(font::SMALL), col);
            last_label = x;
        }
    }

    let tip = match (dragging, current) {
        (Some((a, b)), _) if a != b => tr!("{from} bis {to} – loslassen zum Filtern", from = slot_label(unit, &slots[a].0), to = slot_label(unit, &slots[b].0)),
        (_, Some(i)) => tr!("{month}: {n} Aufnahmen – {hint}", month = slot_label(unit, &slots[i].0), n = fotocore::count_text(slots[i].1.max(0) as u64), hint),
        _ => String::new(),
    };
    if !tip.is_empty() {
        resp.on_hover_text_at_pointer(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> Vec<(String, i64)> {
        ["2024-11", "2024-12", "2025-01", "2025-02"].iter().map(|m| (m.to_string(), 1)).collect()
    }

    fn weeks() -> Vec<(String, i64)> {
        // Montage: 22.12.2025, 29.12.2025, 5.1.2026, 12.1.2026
        ["2025-12-22", "2025-12-29", "2026-01-05", "2026-01-12"].iter().map(|m| (m.to_string(), 1)).collect()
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

    #[test]
    fn week_selection_from_date_filter() {
        let w = weeks();
        assert_eq!(week_selection(&w, "", ""), None);
        assert_eq!(week_selection(&w, "2026", ""), Some((1, 3)), "die Woche über Neujahr gehört dazu");
        assert_eq!(week_selection(&w, "", "2025"), Some((0, 1)));
        assert_eq!(week_selection(&w, "2025-12", "2025-12"), Some((0, 1)));
        assert_eq!(week_selection(&w, "2026-01-06", "2026-01-06"), Some((2, 2)), "ein Tag: seine Woche");
        assert_eq!(week_selection(&w, "2027", ""), None, "ganz außerhalb");
    }

    #[test]
    fn week_range_ends_on_sunday() {
        let w = weeks();
        assert_eq!(range_of(Unit::Week, &w, 1, 2), ("2025-12-29".to_string(), "2026-01-11".to_string()));
        assert_eq!(range_of(Unit::Month, &series(), 0, 1), ("2024-11".to_string(), "2024-12".to_string()));
    }
}
