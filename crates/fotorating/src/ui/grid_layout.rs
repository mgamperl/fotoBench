//! Aufteilung des Galerie-Rasters in Zeilen: Fotozeilen und – je nach Einstellung
//! „Trenner“ (Menü Ansicht) – Trennzeilen mit Datum pro Tag oder Monat bzw. je Unterordner
//! (Ordneransicht „nach Unterordnern gliedern“). Abschnitte lassen sich einklappen: dann
//! steht nur die Trennzeile da, ihre Fotos haben keine Zeile (keine Zelle, nicht anklickbar).
//!
//! Die Galerie zeichnet nur die sichtbaren Zeilen (virtuelles Rendern). Damit Auswahlrahmen,
//! Tastatur-Navigation und „zum aktuellen Bild scrollen“ trotz unterschiedlich hoher Zeilen
//! stimmen, rechnen sie alle über dieses Layout statt über `Position / Spalten`.
//! Grundlage ist das Aufnahmedatum (`Group::taken`, ISO 8601) in Sortierreihenfolge;
//! Fotos ohne Datum bilden eine eigene Gruppe.
//!
//! Das Layout wird nur neu gebaut, wenn sich Ansicht, Spaltenzahl, Kachelgröße oder Trenner
//! ändern ([`LayoutKey`]): Bei 60.000 Aufnahmen kostete der Aufbau je Frame (mit Datumsprüfung
//! jedes Fotos) spürbar Zeit beim Scrollen.

use std::collections::HashSet;
use std::ops::Range;

use chrono::{Datelike, NaiveDate, Weekday};
use eframe::egui::{Pos2, Rect, Vec2};

use fotocore::i18n::{self, Lang};
use fotocore::tr;

use crate::config::Dividers;

/// Eine Zeile des Rasters. Trennzeilen haben einen leeren Bereich (`start == end`, erstes Foto
/// des Abschnitts) und einen Titel.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row {
    /// Oberkante relativ zum Inhalt
    pub y: f32,
    pub h: f32,
    /// Positionen in `App::view`
    pub start: usize,
    pub end: usize,
    /// Trennzeile: Titel und Zahl der Fotos des Abschnitts
    pub header: Option<(String, usize)>,
    /// Trennzeile: Schlüssel des Abschnitts (zum Einklappen) und ob er eingeklappt ist
    pub key: String,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct GridLayout {
    pub cols: usize,
    pub cell: Vec2,
    /// Zellenabstand (Zelle + Lücke)
    pub pitch: Vec2,
    pub rows: Vec<Row>,
    pub height: f32,
    /// Länge der Ansicht beim Aufbau
    pub len: usize,
}

/// Wovon das Layout abhängt. `view_gen` zählt jede Änderung der Ansicht (`App::view`) hoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LayoutKey {
    pub view_gen: u64,
    pub len: usize,
    pub cols: usize,
    pub cell: Vec2,
    pub gap: Vec2,
    pub header_h: f32,
    pub mode: Dividers,
    /// zählt jede Änderung der eingeklappten Abschnitte hoch
    pub collapse_gen: u64,
}

/// Galerie-Layout samt dem Schlüssel, für den es gebaut wurde.
#[derive(Debug, Default)]
pub(super) struct CachedLayout {
    key: Option<LayoutKey>,
}

impl CachedLayout {
    /// Baut `layout` mit `build` neu, wenn sich `key` geändert hat. Gibt zurück, ob neu gebaut wurde.
    pub fn ensure(&mut self, layout: &mut GridLayout, key: LayoutKey, build: impl FnOnce() -> GridLayout) -> bool {
        if self.key == Some(key) && layout.len == key.len {
            return false;
        }
        *layout = build();
        self.key = Some(key);
        true
    }
}

/// Schlüssel eines Abschnitts: Tag „JJJJ-MM-TT“ bzw. Monat „JJJJ-MM“, `None` = ohne Datum.
fn key(taken: &str, mode: Dividers) -> Option<&str> {
    let n = match mode {
        Dividers::None => return Some(""),
        Dividers::Day => 10,
        Dividers::Month => 7,
        Dividers::Folder => return Some(taken),
    };
    let k = taken.get(..n)?;
    NaiveDate::parse_from_str(taken.get(..10)?, "%Y-%m-%d").ok().map(|_| k)
}

fn weekday(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => tr!("Montag"),
        Weekday::Tue => tr!("Dienstag"),
        Weekday::Wed => tr!("Mittwoch"),
        Weekday::Thu => tr!("Donnerstag"),
        Weekday::Fri => tr!("Freitag"),
        Weekday::Sat => tr!("Samstag"),
        Weekday::Sun => tr!("Sonntag"),
    }
}

/// Titel einer Trennzeile, z. B. „Samstag, 6. September 2013“ bzw. „September 2013“
/// (englisch „Saturday, September 6, 2013“).
pub(super) fn title(taken: &str, mode: Dividers) -> String {
    if mode == Dividers::Folder {
        return taken.to_string();
    }
    let Some(d) = taken.get(..10).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) else {
        return tr!("Ohne Aufnahmedatum").into();
    };
    let month = i18n::month_name(d.month());
    let wd = weekday(d.weekday());
    match mode {
        Dividers::Month => format!("{month} {}", d.year()),
        _ if i18n::lang() == Lang::En => format!("{wd}, {month} {}, {}", d.day(), d.year()),
        _ => format!("{wd}, {}. {month} {}", d.day(), d.year()),
    }
}

impl GridLayout {
    /// Baut das Layout. `taken(pos)` liefert das Aufnahmedatum des Fotos an Position `pos`
    /// (bei [`Dividers::Folder`] den Ordner). Gibt es nur einen Abschnitt, entfallen die
    /// Trennzeilen. Abschnitte, deren Schlüssel ([`section_key`]) in `collapsed` steht, zeigen
    /// nur ihre Trennzeile.
    #[allow(clippy::too_many_arguments)]
    pub fn build<'a>(
        len: usize,
        cols: usize,
        cell: Vec2,
        gap: Vec2,
        header_h: f32,
        mode: Dividers,
        collapsed: &HashSet<String>,
        taken: impl Fn(usize) -> &'a str,
    ) -> GridLayout {
        let cols = cols.max(1);
        let pitch = cell + gap;
        // Abschnitte: (Start, Ende, Titel, Schlüssel)
        let mut sections: Vec<(usize, usize, String, String)> = Vec::new();
        if mode == Dividers::None {
            sections.push((0, len, String::new(), String::new()));
        } else {
            let mut last: Option<Option<&str>> = None;
            for pos in 0..len {
                let t = taken(pos);
                let k = key(t, mode);
                if last != Some(k) {
                    if let Some(s) = sections.last_mut() {
                        s.1 = pos;
                    }
                    sections.push((pos, len, title(t, mode), section_key(t, mode)));
                    last = Some(k);
                }
            }
        }
        let headers = sections.len() > 1;
        let mut rows = Vec::new();
        let mut y = 0.0;
        for (start, end, t, key) in sections {
            if headers {
                let folded = collapsed.contains(&key);
                rows.push(Row { y, h: header_h, start, end: start, header: Some((t, end - start)), key, collapsed: folded });
                y += header_h;
                if folded {
                    continue;
                }
            }
            let mut p = start;
            while p < end {
                let e = (p + cols).min(end);
                rows.push(Row { y, h: pitch.y, start: p, end: e, header: None, key: String::new(), collapsed: false });
                y += pitch.y;
                p = e;
            }
        }
        GridLayout { cols, cell, pitch, rows, height: y, len }
    }

    /// Index der Fotozeile, die `pos` enthält (bei zu großem `pos` die letzte).
    pub fn row_of(&self, pos: usize) -> Option<usize> {
        let i = self.rows.partition_point(|r| r.end <= pos);
        if i < self.rows.len() {
            Some(i)
        } else {
            self.rows.iter().rposition(|r| r.header.is_none())
        }
    }

    /// Zellenrechteck relativ zum Inhalt (`None` in einem eingeklappten Abschnitt).
    pub fn cell_rect(&self, pos: usize) -> Option<Rect> {
        let r = &self.rows[self.row_of(pos)?];
        if pos < r.start || pos >= r.end {
            return None;
        }
        let col = pos - r.start;
        Some(Rect::from_min_size(Pos2::new(col as f32 * self.pitch.x, r.y), self.cell))
    }

    /// Bereich, der beim Scrollen zu `pos` sichtbar sein soll: die Zelle, beim ersten Foto
    /// eines Abschnitts samt Trennzeile darüber.
    pub fn reveal_rect(&self, pos: usize) -> Option<Rect> {
        let i = self.row_of(pos)?;
        let mut rect = self.cell_rect(pos)?;
        if i > 0 && self.rows[i - 1].header.is_some() {
            rect.min.y = self.rows[i - 1].y;
        }
        Some(rect)
    }

    /// Zeilen, die den Bereich `y0..y1` (relativ zum Inhalt) berühren.
    pub fn rows_in(&self, y0: f32, y1: f32) -> Range<usize> {
        let a = self.rows.partition_point(|r| r.y + r.h <= y0);
        let b = self.rows.partition_point(|r| r.y < y1);
        a..b.max(a)
    }

    /// Foto unter dem Punkt `p` (relativ zum Inhalt), nur innerhalb der Zelle selbst.
    pub fn pos_at(&self, p: Pos2) -> Option<usize> {
        if p.x < 0.0 || p.y < 0.0 {
            return None;
        }
        let r = self.rows.get(self.rows_in(p.y, p.y + 0.001).start)?;
        if r.header.is_some() || p.y - r.y > self.cell.y {
            return None;
        }
        let c = (p.x / self.pitch.x) as usize;
        let pos = r.start + c;
        (c < self.cols && p.x - c as f32 * self.pitch.x <= self.cell.x && pos < r.end).then_some(pos)
    }

    /// Alle Fotos, deren Zelle `area` (relativ zum Inhalt) berührt, in Reihenfolge.
    pub fn hits(&self, area: Rect) -> Vec<usize> {
        let mut out = Vec::new();
        for r in &self.rows[self.rows_in(area.top(), area.bottom() + 0.001)] {
            for pos in r.start..r.end {
                let col = pos - r.start;
                let cr = Rect::from_min_size(Pos2::new(col as f32 * self.pitch.x, r.y), self.cell);
                if cr.intersects(area) {
                    out.push(pos);
                }
            }
        }
        out
    }

    /// Position eine oder mehrere Fotozeilen über (`drows < 0`) bzw. unter `pos`, möglichst in
    /// derselben Spalte; Trennzeilen werden übersprungen. Am Anfang/Ende: erstes/letztes Foto.
    pub fn vertical(&self, pos: usize, drows: i64) -> usize {
        if self.len == 0 {
            return 0;
        }
        let pos = pos.min(self.len - 1);
        let photo: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].header.is_none()).collect();
        let Some(i) = self.row_of(pos) else { return pos };
        let Some(k) = photo.iter().position(|&x| x == i) else { return pos };
        let target = k as i64 + drows;
        if target < 0 {
            return 0;
        }
        if target >= photo.len() as i64 {
            return self.len - 1;
        }
        let col = pos - self.rows[i].start;
        let r = &self.rows[photo[target as usize]];
        (r.start + col).min(r.end - 1)
    }

    /// Foto, das beim Scroll-Offset `off` (sichtbare Höhe `vh`) an seiner Stelle bleiben soll,
    /// wenn sich die Ansicht ändert: `cur`, wenn es sichtbar ist, sonst das erste sichtbare.
    /// Gibt (Position, Abstand der Kachel zur Oberkante des sichtbaren Bereichs) zurück.
    pub fn anchor(&self, cur: usize, off: f32, vh: f32) -> Option<(usize, f32)> {
        if vh <= 0.0 || self.len == 0 {
            return None;
        }
        if cur < self.len
            && let Some(r) = self.cell_rect(cur)
            && r.bottom() > off
            && r.top() < off + vh
        {
            return Some((cur, r.top() - off));
        }
        let r = self.rows[self.rows_in(off, off + vh)].iter().find(|r| r.header.is_none() && r.end > r.start)?;
        Some((r.start, r.y - off))
    }

    /// Scroll-Offset, bei dem das Foto `pos` wieder `dy` unter der Oberkante steht.
    pub fn anchored_offset(&self, pos: usize, dy: f32) -> Option<f32> {
        if pos >= self.len {
            return None;
        }
        Some((self.cell_rect(pos)?.top() - dy).max(0.0))
    }

    /// Trennzeile des eingeklappten Abschnitts, in dem `pos` liegt.
    pub fn folded_header(&self, pos: usize) -> Option<&Row> {
        self.rows.iter().find(|r| r.collapsed && r.header.as_ref().is_some_and(|(_, n)| (r.start..r.start + n).contains(&pos)))
    }

    /// Fotos des Abschnitts, zu dem die Trennzeile `row` gehört.
    pub fn section(&self, row: usize) -> Range<usize> {
        match self.rows.get(row) {
            Some(Row { start, header: Some((_, n)), .. }) => *start..start + n,
            _ => 0..0,
        }
    }
}

/// Schlüssel eines Abschnitts zum Einklappen (Art und Tag/Monat/Ordner).
pub(super) fn section_key(taken: &str, mode: Dividers) -> String {
    format!("{mode:?}:{}", key(taken, mode).unwrap_or("-").to_lowercase())
}

/// Positionen zum Vorladen beim Scroll-Offset `off` (sichtbare Höhe `vh`): erst die sichtbaren
/// Zeilen, dann abwechselnd darunter und darüber bis eine Bildschirmhöhe weit, höchstens `max`.
/// Mit dem Abstand der Zeile zum sichtbaren Bereich (0 = sichtbar).
pub(super) fn prefetch(l: &GridLayout, off: f32, vh: f32, max: usize) -> Vec<(usize, f32)> {
    let mut out = Vec::new();
    if vh <= 0.0 || l.rows.is_empty() {
        return out;
    }
    let vis = l.rows_in(off, off + vh);
    let push = |r: &Row, dist: f32, out: &mut Vec<(usize, f32)>| {
        for pos in r.start..r.end {
            if out.len() < max {
                out.push((pos, dist));
            }
        }
    };
    for r in &l.rows[vis.clone()] {
        push(r, 0.0, &mut out);
    }
    let (mut below, mut above) = (vis.end, vis.start);
    loop {
        let mut more = false;
        if let Some(r) = l.rows.get(below).filter(|r| r.y - (off + vh) < vh) {
            push(r, r.y - (off + vh), &mut out);
            below += 1;
            more = true;
        }
        if above > 0 && off - (l.rows[above - 1].y + l.rows[above - 1].h) < vh {
            above -= 1;
            let r = &l.rows[above];
            push(r, off - (r.y + r.h), &mut out);
            more = true;
        }
        if !more || out.len() >= max {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(dates: &[&str], cols: usize, mode: Dividers) -> GridLayout {
        GridLayout::build(dates.len(), cols, Vec2::new(100.0, 100.0), Vec2::new(10.0, 10.0), 30.0, mode, &HashSet::new(), |p| dates[p])
    }

    const DATES: [&str; 7] = ["", "2013-09-06T10:00:00", "2013-09-06T11:00:00", "2013-09-06T12:00:00", "2013-09-07T09:00:00", "2013-10-01T08:00:00", "2013-10-01T09:00:00"];

    #[test]
    fn titel_deutsch() {
        assert_eq!(title("2013-09-07T10:00:00", Dividers::Day), "Samstag, 7. September 2013");
        assert_eq!(title("2013-03-06", Dividers::Month), "März 2013");
        assert_eq!(title("", Dividers::Day), "Ohne Aufnahmedatum");
        assert_eq!(title("kaputt", Dividers::Month), "Ohne Aufnahmedatum");
    }

    #[test]
    fn ohne_trenner_wie_bisher() {
        let l = layout(&DATES, 3, Dividers::None);
        assert_eq!(l.rows.len(), 3);
        assert!(l.rows.iter().all(|r| r.header.is_none()));
        assert_eq!(l.height, 330.0);
        assert_eq!(l.cell_rect(4).map(|r| r.min), Some(Pos2::new(110.0, 110.0)));
        assert_eq!(l.vertical(4, -1), 1);
        assert_eq!(l.vertical(4, 1), 6);
        assert_eq!(l.vertical(1, -1), 0);
        assert_eq!(l.vertical(5, 4), 6);
    }

    #[test]
    fn abschnitte_pro_tag_und_monat() {
        let l = layout(&DATES, 2, Dividers::Day);
        let heads: Vec<(String, usize)> = l.rows.iter().filter_map(|r| r.header.clone()).collect();
        assert_eq!(heads.len(), 4);
        assert_eq!(heads[0], ("Ohne Aufnahmedatum".into(), 1));
        assert_eq!(heads[1], ("Freitag, 6. September 2013".into(), 3));
        assert_eq!(heads[3].1, 2);
        let m = layout(&DATES, 2, Dividers::Month);
        let heads: Vec<String> = m.rows.iter().filter_map(|r| r.header.clone().map(|h| h.0)).collect();
        assert_eq!(heads, ["Ohne Aufnahmedatum", "September 2013", "Oktober 2013"]);
        // ein einziger Abschnitt: keine Trennzeile
        let one = layout(&DATES[1..4], 2, Dividers::Day);
        assert!(one.rows.iter().all(|r| r.header.is_none()));
    }

    #[test]
    fn layout_nur_bei_aenderung_neu() {
        let key = LayoutKey { view_gen: 1, len: DATES.len(), cols: 2, cell: Vec2::new(100.0, 100.0), gap: Vec2::new(10.0, 10.0), header_h: 30.0, mode: Dividers::Day, collapse_gen: 0 };
        let mut cache = CachedLayout::default();
        let mut l = GridLayout::default();
        let builds = std::cell::Cell::new(0);
        let build = |k: LayoutKey| {
            builds.set(builds.get() + 1);
            GridLayout::build(k.len, k.cols, k.cell, k.gap, k.header_h, k.mode, &HashSet::new(), |p| DATES[p])
        };
        assert!(cache.ensure(&mut l, key, || build(key)));
        assert!(!cache.ensure(&mut l, key, || build(key)));
        assert_eq!(builds.get(), 1);
        assert_eq!(l.len, DATES.len());
        // neue Ansicht, andere Spaltenzahl, andere Trenner: neu bauen
        for k in [LayoutKey { view_gen: 2, ..key }, LayoutKey { view_gen: 2, cols: 3, ..key }, LayoutKey { view_gen: 2, cols: 3, mode: Dividers::Month, ..key }] {
            assert!(cache.ensure(&mut l, k, || build(k)));
        }
        assert_eq!(builds.get(), 4);
        assert_eq!(l.cols, 3);
        // fremd ersetztes Layout (z. B. `mem::take`) wird erkannt
        l = GridLayout::default();
        let k = LayoutKey { view_gen: 2, cols: 3, mode: Dividers::Month, ..key };
        assert!(cache.ensure(&mut l, k, || build(k)));
    }

    #[test]
    fn vorladen_rund_um_den_sichtbaren_bereich() {
        // 20 Fotos, 2 Spalten, Zeilenhöhe 110; sichtbar 220..330 = Zeile 2 (Fotos 4, 5)
        let dates = [""; 20];
        let l = layout(&dates, 2, Dividers::None);
        let got: Vec<usize> = prefetch(&l, 220.0, 110.0, 100).into_iter().map(|(p, _)| p).collect();
        // sichtbar, dann darunter/darüber im Wechsel, eine Bildschirmhöhe weit
        assert_eq!(got, vec![4, 5, 6, 7, 2, 3]);
        let got = prefetch(&l, 220.0, 110.0, 3);
        assert_eq!(got.len(), 3);
        assert_eq!(got[2], (6, 0.0));
        assert!(prefetch(&l, 0.0, 0.0, 10).is_empty());
    }

    #[test]
    fn stelle_halten() {
        // 3 Spalten, Zeilenhöhe 110, ohne Trenner: Foto 4 steht in Zeile 1 (y 110)
        let l = layout(&DATES, 3, Dividers::None);
        // aktuelles Foto sichtbar: es selbst, 10 Punkte unter der Oberkante
        assert_eq!(l.anchor(4, 100.0, 150.0), Some((4, 10.0)));
        // aktuelles Foto nicht sichtbar: erstes sichtbares (Zeile 1 beginnt mit Foto 3)
        assert_eq!(l.anchor(0, 150.0, 100.0), Some((3, -40.0)));
        assert_eq!(l.anchor(0, 0.0, 0.0), None);
        // nach dem Neuaufbau mit zwei Fotos mehr davor (andere Position): Offset so, dass es
        // wieder an derselben Stelle steht
        let more = layout(&["", "", DATES[0], DATES[1], DATES[2], DATES[3], DATES[4], DATES[5], DATES[6]], 3, Dividers::None);
        assert_eq!(more.anchored_offset(6, 10.0), Some(210.0));
        assert_eq!(more.anchored_offset(6, -40.0), Some(260.0));
        assert_eq!(more.anchored_offset(0, 10.0), Some(0.0));
        assert_eq!(more.anchored_offset(99, 0.0), None);
        // mit Trennzeilen: Trennzeilen werden nie zum Anker
        let d = layout(&DATES, 2, Dividers::Day);
        assert_eq!(d.anchor(99, 0.0, 50.0), Some((0, 30.0)));
        // nur eine Trennzeile sichtbar: kein Anker
        assert_eq!(d.anchor(99, 0.0, 20.0), None);
    }

    #[test]
    fn navigation_und_treffer_mit_trennern() {
        // Zeilen: H(ohne) [0] | H(6.9.) [1,2] [3] | H(7.9.) [4] | H(1.10.) [5,6]
        let l = layout(&DATES, 2, Dividers::Day);
        assert_eq!(l.vertical(2, 1), 3);
        assert_eq!(l.vertical(3, 1), 4);
        assert_eq!(l.vertical(4, 1), 5);
        assert_eq!(l.vertical(1, -1), 0);
        assert_eq!(l.vertical(6, -1), 4);
        assert_eq!(l.vertical(6, -100), 0);
        assert_eq!(l.vertical(0, 100), 6);
        // Zelle von Foto 1 liegt unter zwei Trennzeilen und einer Fotozeile
        let r1 = l.cell_rect(1).unwrap();
        assert_eq!(r1.min.y, 30.0 + 110.0 + 30.0);
        assert_eq!(l.pos_at(r1.center()), Some(1));
        assert_eq!(l.pos_at(Pos2::new(5.0, 5.0)), None); // Trennzeile
        assert_eq!(l.reveal_rect(1).unwrap().min.y, 140.0);
        // Rahmen über zwei Abschnitte
        let area = Rect::from_min_max(Pos2::new(5.0, r1.center().y), Pos2::new(50.0, l.cell_rect(4).unwrap().center().y));
        assert_eq!(l.hits(area), vec![1, 3, 4]);
        // Abschnitt einer Trennzeile
        assert_eq!(l.section(2), 1..4);
        // Position hinter dem Ende (Layout eines älteren Frames)
        assert_eq!(l.vertical(99, -1), 4);
    }

    #[test]
    fn folders_and_collapsed_sections() {
        let folders = [r"C:\Fotos\01", r"C:\Fotos\01", r"C:\Fotos\01", r"C:\Fotos\02", r"C:\Fotos\02"];
        let build = |c: &HashSet<String>| GridLayout::build(folders.len(), 2, Vec2::new(100.0, 100.0), Vec2::new(10.0, 10.0), 30.0, Dividers::Folder, c, |p| folders[p]);
        let l = build(&HashSet::new());
        let heads: Vec<(String, usize)> = l.rows.iter().filter_map(|r| r.header.clone()).collect();
        assert_eq!(heads, [(r"C:\Fotos\01".to_string(), 3), (r"C:\Fotos\02".to_string(), 2)]);
        // ersten Abschnitt einklappen: nur noch seine Trennzeile, Fotos ohne Zelle
        let key = l.rows[0].key.clone();
        assert_eq!(key, section_key(r"c:\fotos\01", Dividers::Folder));
        let c: HashSet<String> = [key].into_iter().collect();
        let f = build(&c);
        assert!(f.rows[0].collapsed);
        assert_eq!(f.rows.len(), 3, "Trennzeile, Trennzeile, eine Fotozeile");
        assert!(f.cell_rect(1).is_none() && f.cell_rect(0).is_none());
        assert_eq!(f.cell_rect(3).map(|r| r.top()), Some(60.0));
        assert_eq!(f.folded_header(2).map(|r| r.start), Some(0));
        assert!(f.folded_header(4).is_none());
        assert_eq!(f.height, 30.0 + 30.0 + 110.0);
        assert_eq!(f.pos_at(Pos2::new(5.0, 70.0)), Some(3));
    }

}
