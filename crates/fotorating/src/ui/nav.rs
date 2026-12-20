//! Navigation: Blättern, Auswahl (Strg/Umschalt), Wechsel zwischen Galerie, Einzelbild und
//! Vergleich sowie Zoom am Fokuspunkt.

use std::path::Path;
use std::time::Instant;

use fotocore::tr;
use fotocore::xmp::Pick;

use super::{App, Mode, View};

/// Höchstens so viele Bilder im Vergleich (3 × 3 – darüber werden die Bilder zu klein,
/// um Schärfe und Details noch zu beurteilen).
pub(super) const MAX_COMPARE: usize = 9;

/// Zoom im Vergleich per Tastatur: gemeinsam auf die Bildmitte (Leertaste) oder jedes Bild
/// auf seinen eigenen Fokuspunkt (Strg+Leertaste).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CmpZoom {
    Center,
    Focus,
}

impl App {
    pub(super) fn go(&mut self, delta: i64) {
        if self.view.is_empty() {
            return;
        }
        let new = self.step_pos(delta);
        self.set_cur(new, false, false);
    }

    /// Neue Position nach `delta` Schritten. Im Einzelbild mit „Abgelehnte überspringen“
    /// werden die beim Öffnen schon abgelehnten Aufnahmen ausgelassen; gibt es in der
    /// Richtung keine andere, bleibt es beim aktuellen Bild.
    pub(super) fn step_pos(&self, delta: i64) -> usize {
        let n = self.view.len() as i64;
        let target = (self.cur as i64 + delta).clamp(0, n - 1);
        if self.mode != Mode::Loupe || !self.settings.skip_rejected || self.loupe_skip.is_empty() || delta == 0 {
            return target as usize;
        }
        step_skipping(self.cur, self.view.len(), delta, |p| self.groups.get(self.view[p]).is_some_and(|g| self.loupe_skip.contains(&g.key())))
    }

    /// Einzelbild geöffnet (nicht aus dem Vergleich zurück): abgelehnte Aufnahmen merken.
    /// Was in dieser Runde abgelehnt wird, bleibt erreichbar, bis man das Einzelbild verlässt.
    pub(super) fn track_loupe_session(&mut self) {
        if self.mode == Mode::Loupe && !matches!(self.last_mode, Mode::Loupe | Mode::Compare) {
            self.loupe_skip = self.view.iter().filter_map(|&gi| self.groups.get(gi)).filter(|g| g.labels.pick == Pick::Rejected).map(|g| g.key()).collect();
        }
        self.last_mode = self.mode;
    }

    pub(super) fn set_cur(&mut self, pos: usize, ctrl: bool, shift: bool) {
        if self.view.is_empty() {
            return;
        }
        let pos = pos.min(self.view.len() - 1);
        let gi = self.view[pos];
        if shift {
            let a = self.anchor.unwrap_or(self.cur);
            let (lo, hi) = (a.min(pos), a.max(pos));
            self.selected = (lo..=hi).map(|p| self.view[p]).collect();
        } else if ctrl {
            if !self.selected.insert(gi) {
                self.selected.remove(&gi);
            }
            self.anchor = Some(pos);
        } else {
            self.selected.clear();
            self.selected.insert(gi);
            self.anchor = Some(pos);
        }
        if pos != self.cur {
            self.last_nav = Instant::now();
            // Zoom beibehalten, aber auf den Fokuspunkt des neuen Bildes setzen
            if self.loupe_view.scale.is_some() {
                self.loupe_view.follow_focus = true;
                self.loupe_view.center = (0.5, 0.5);
            }
        }
        self.cur = pos;
        self.scroll_to_cur = true;
    }

    pub(super) fn enter_compare(&mut self) {
        let mut items: Vec<usize> = if self.selected.len() >= 2 {
            let mut v: Vec<usize> = self.selected.iter().copied().collect();
            v.sort();
            v
        } else {
            let c = self.cur;
            let next = if c + 1 < self.view.len() { c + 1 } else { c.saturating_sub(1) };
            [c, next].iter().filter_map(|&p| self.view.get(p).copied()).collect()
        };
        items.dedup();
        self.enter_compare_with(items);
    }

    /// Vergleich mit diesen Aufnahmen (Indizes in `groups`) öffnen; aktiv wird immer das erste
    /// Bild (von dort aus wird der Reihe nach bewertet, Auto-Weiter geht nach rechts).
    pub(super) fn enter_compare_with(&mut self, mut items: Vec<usize>) {
        items.truncate(MAX_COMPARE);
        if items.len() < 2 {
            self.set_status(tr!("Für den Vergleich mindestens zwei Bilder"), true);
            return;
        }
        self.cmp_active = 0;
        self.cmp_views = vec![View::default(); items.len()];
        self.cmp_items = items;
        self.cmp_zoom = None;
        if self.mode != Mode::Compare {
            self.cmp_return = return_mode(self.mode);
        }
        self.mode = Mode::Compare;
    }

    /// Strg+→: das nächste Bild der Reihenfolge (nach dem letzten verglichenen) dazunehmen.
    pub(super) fn compare_add(&mut self) {
        if self.cmp_items.len() >= MAX_COMPARE {
            self.set_status(tr!("Im Vergleich höchstens {max} Bilder", max = MAX_COMPARE), true);
            return;
        }
        let Some(gi) = next_to_add(&self.view, &self.cmp_items) else {
            self.set_status(tr!("Kein weiteres Bild zum Vergleichen"), true);
            return;
        };
        // Neues Bild im gleichen Zoom wie die anderen zeigen
        let view = match (self.cmp_views.iter().find_map(|v| v.scale), self.cmp_zoom) {
            (None, _) => View::default(),
            (Some(s), Some(CmpZoom::Center)) => View { scale: Some(s), center: (0.5, 0.5), follow_focus: false },
            (Some(s), _) => View { scale: Some(s), center: (0.5, 0.5), follow_focus: true },
        };
        self.cmp_views.truncate(self.cmp_items.len());
        self.cmp_items.push(gi);
        self.cmp_views.push(view);
    }

    /// Strg+←: das zuletzt hinzugekommene Bild aus dem Vergleich nehmen (mindestens zwei bleiben).
    pub(super) fn compare_remove(&mut self) {
        if self.cmp_items.len() <= 2 {
            self.set_status(tr!("Im Vergleich mindestens zwei Bilder"), true);
            return;
        }
        self.cmp_items.pop();
        self.cmp_views.truncate(self.cmp_items.len());
        self.cmp_active = self.cmp_active.min(self.cmp_items.len() - 1);
    }

    /// Leertaste (Mitte) bzw. Strg+Leertaste (Fokuspunkte) im Vergleich: alle Bilder zoomen;
    /// derselbe Befehl noch einmal passt wieder ein.
    pub(super) fn compare_zoom(&mut self, want: CmpZoom) {
        let zoomed = self.cmp_views.iter().take(self.cmp_items.len()).any(|v| v.scale.is_some());
        let next = zoom_action(zoomed, self.cmp_zoom, want);
        self.cmp_zoom = next;
        let z = self.settings.zoom;
        self.cmp_views.resize(self.cmp_items.len(), View::default());
        for k in 0..self.cmp_items.len() {
            let f = match next {
                Some(CmpZoom::Focus) => self.display_path(self.cmp_items[k]).and_then(|p| self.focus_of(&p)),
                _ => None,
            };
            self.cmp_views[k] = match next {
                None => View::default(),
                Some(CmpZoom::Center) => View { scale: Some(z), center: (0.5, 0.5), follow_focus: false },
                // Fokuspunkt noch unbekannt (Info lädt noch): übernehmen, sobald er da ist
                Some(CmpZoom::Focus) => View { scale: Some(z), center: f.unwrap_or((0.5, 0.5)), follow_focus: f.is_none() },
            };
        }
        self.set_status(
            match next {
                None => tr!("Vergleich: eingepasst"),
                Some(CmpZoom::Center) => tr!("Vergleich: alle Bilder auf die Mitte gezoomt"),
                Some(CmpZoom::Focus) => tr!("Vergleich: jedes Bild auf seinen Fokuspunkt gezoomt"),
            },
            false,
        );
    }

    /// Im Vergleich das aktive Bild durch das vorige/nächste der Liste ersetzen.
    pub(super) fn compare_step(&mut self, delta: i64) {
        let Some(&gi) = self.cmp_items.get(self.cmp_active) else { return };
        let Some(pos) = self.view.iter().position(|&i| i == gi) else { return };
        let mut p = pos as i64;
        loop {
            p += delta;
            if p < 0 || p >= self.view.len() as i64 {
                return;
            }
            let cand = self.view[p as usize];
            if !self.cmp_items.contains(&cand) {
                self.cmp_items[self.cmp_active] = cand;
                let v = &mut self.cmp_views[self.cmp_active];
                if v.scale.is_some() {
                    v.follow_focus = true;
                }
                self.cur = p as usize;
                return;
            }
        }
    }

    /// Im Vergleich folgt das aktuelle Bild (Info-Spalte, Statusleiste) dem aktiven
    /// Vergleichsbild – egal ob per Klick, Pfeiltaste oder Tausch gewechselt. Jeden Frame.
    pub(super) fn sync_compare_cur(&mut self) {
        if self.mode != Mode::Compare {
            return;
        }
        if let Some(&gi) = self.cmp_items.get(self.cmp_active)
            && self.current_idx() != Some(gi)
            && let Some(p) = self.view.iter().position(|&i| i == gi)
        {
            self.cur = p;
        }
    }

    /// Vergleich ↑/↓: Liegen die Bilder in mehreren Reihen, wird das Bild in der Reihe
    /// darüber/darunter aktiv; in einer einzigen Reihe tauscht ↑/↓ wie bisher das aktive Bild
    /// gegen das vorherige/nächste (wie Umschalt/Strg+↑/↓).
    pub(super) fn compare_vertical(&mut self, drow: i64) {
        match compare_row_target(self.cmp_active, self.cmp_items.len(), self.cmp_cols, drow) {
            Some(k) => self.cmp_active = k,
            None if self.cmp_items.len() <= self.cmp_cols.max(1) => self.compare_step(drow),
            None => {}
        }
    }

    pub(super) fn leave_compare(&mut self) {
        if let Some(&gi) = self.cmp_items.get(self.cmp_active) {
            if let Some(p) = self.view.iter().position(|&i| i == gi) {
                self.cur = p;
            }
        }
        self.mode = return_mode(self.cmp_return);
    }

    fn focus_of(&self, path: &Path) -> Option<(f32, f32)> {
        self.infos.get(path).and_then(|i| i.focus)
    }

    /// Leertaste: zwischen Einpassen und Zoom auf den Fokuspunkt wechseln.
    pub(super) fn toggle_zoom(&mut self) {
        let z = self.settings.zoom;
        match self.mode {
            Mode::Loupe => {
                if self.loupe_view.scale.is_some() {
                    self.loupe_view = View::default();
                } else {
                    let f = self.current_idx().and_then(|g| self.display_path(g)).and_then(|p| self.focus_of(&p));
                    self.loupe_view = View { scale: Some(z), center: f.unwrap_or((0.5, 0.5)), follow_focus: f.is_none() };
                }
            }
            Mode::Compare => self.compare_zoom(CmpZoom::Center),
            Mode::Grid => {
                self.mode = Mode::Loupe;
                self.toggle_zoom();
            }
            Mode::Persons | Mode::Duplicates | Mode::Activity => {}
        }
    }

    /// Galerie: `drows` Fotozeilen hoch/runter, Trennzeilen zählen nicht mit.
    /// Galerie: eine oder mehrere Zeilen weiter. Umschalt markiert alles vom Anker bis zum
    /// Ziel, Strg nimmt das Zielbild zur Markierung dazu (siehe [`Self::move_to`]).
    pub(super) fn nav_rows(&mut self, drows: i64, ctrl: bool, shift: bool) {
        if self.view.is_empty() {
            return;
        }
        let new = if self.grid_layout.len == self.view.len() {
            self.grid_layout.vertical(self.cur, drows)
        } else {
            // Layout noch nicht zur Ansicht passend (erster Frame nach einer Änderung)
            self.step_pos(drows * self.grid_cols as i64)
        };
        self.move_to(new, ctrl, shift);
    }

    pub(super) fn nav(&mut self, delta: i64, ctrl: bool, shift: bool) {
        if self.view.is_empty() {
            return;
        }
        let new = self.step_pos(delta);
        self.move_to(new, ctrl, shift);
    }

    /// Tastatur-Bewegung zu `pos`. Umschalt markiert den Bereich vom Anker bis `pos` (in der
    /// Galerie und im Einzelbild – dort sichtbar im Filmstreifen, C vergleicht die Markierung).
    /// Nur in der Galerie nimmt Strg das Bild bei `pos` zur bisherigen Markierung dazu (es wird
    /// zum neuen Anker); ohne Taste ist nur `pos` markiert.
    fn move_to(&mut self, pos: usize, ctrl: bool, shift: bool) {
        let grid = self.mode == Mode::Grid;
        if grid && ctrl && !shift {
            let keep = std::mem::take(&mut self.selected);
            self.set_cur(pos, false, false);
            self.selected.extend(keep);
        } else {
            self.set_cur(pos, false, shift && (grid || self.mode == Mode::Loupe));
        }
    }
}

/// Wohin der Vergleich beim Verlassen zurückkehrt: in die Galerie, wenn er von dort kam,
/// sonst ins Einzelbild.
fn return_mode(from: Mode) -> Mode {
    if from == Mode::Grid { Mode::Grid } else { Mode::Loupe }
}

/// Nächstes Bild für den Vergleich: das erste nach dem hintersten verglichenen Bild der
/// Reihenfolge `view`, das noch nicht dabei ist; am Ende der Liste das nächste davor.
fn next_to_add(view: &[usize], items: &[usize]) -> Option<usize> {
    let pos: Vec<usize> = items.iter().filter_map(|i| view.iter().position(|v| v == i)).collect();
    let (lo, hi) = (pos.iter().min().copied().unwrap_or(0), pos.iter().max().copied().unwrap_or(0));
    let fresh = |p: &usize| !items.contains(&view[*p]);
    (hi + 1..view.len()).find(fresh).or_else(|| (0..lo).rev().find(fresh)).map(|p| view[p])
}

/// Neuer Zoomzustand im Vergleich (`None` = eingepasst): derselbe Befehl noch einmal – oder
/// die Leertaste nach Zoomen mit der Maus – passt ein, sonst wird auf `want` gezoomt.
fn zoom_action(zoomed: bool, last: Option<CmpZoom>, want: CmpZoom) -> Option<CmpZoom> {
    if zoomed && (last == Some(want) || last.is_none()) { None } else { Some(want) }
}

/// Bild eine Reihe über/unter `active` im Vergleichs-Raster (`n` Bilder, `cols` Spalten).
/// In einer unvollständigen letzten Reihe ohne Bild direkt darunter wird ihr letztes Bild
/// gewählt; über die erste bzw. letzte Reihe hinaus `None` (ebenso bei nur einer Reihe).
fn compare_row_target(active: usize, n: usize, cols: usize, drow: i64) -> Option<usize> {
    let cols = cols.max(1);
    let rows = n.div_ceil(cols);
    let row = (active / cols) as i64 + drow;
    if rows <= 1 || row < 0 || row >= rows as i64 {
        return None;
    }
    let k = row as usize * cols + active % cols;
    Some(k.min(n - 1))
}

/// Spalten und Zeilen für `n` Vergleichsbilder in einer Fläche `w` × `h` (Punkte), so dass
/// die Bilder (Seitenverhältnis 3:2, `foot` Punkte Fußzeile je Feld) möglichst groß werden.
pub(super) fn compare_grid(n: usize, w: f32, h: f32, foot: f32) -> (usize, usize) {
    let n = n.max(1);
    let mut best = (n, 1);
    let mut best_size = -1.0f32;
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        // leere Spalten oder Zeilen wären verschenkter Platz
        if (cols - 1) * rows >= n || cols * (rows - 1) >= n {
            continue;
        }
        let cw = w / cols as f32;
        let ch = (h / rows as f32 - foot).max(1.0);
        // Breite des eingepassten 3:2-Bildes
        let size = cw.min(ch * 1.5);
        if size > best_size + 0.5 {
            best = (cols, rows);
            best_size = size;
        }
    }
    best
}

/// Position nach `delta` Schritten ab `cur` (von `n`), Positionen mit `skip` ausgelassen:
/// erst weiter in Blätterrichtung, dann (bei Pos1/Ende, Bild↑/↓) zurück. Gibt es keine
/// andere, bleibt es bei `cur`.
fn step_skipping(cur: usize, n: usize, delta: i64, skip: impl Fn(usize) -> bool) -> usize {
    let n = n as i64;
    let target = (cur as i64 + delta).clamp(0, n - 1);
    let dir = delta.signum();
    let mut p = target;
    while (0..n).contains(&p) && p != cur as i64 && skip(p as usize) {
        p += dir;
    }
    if (0..n).contains(&p) {
        return p as usize;
    }
    let mut p = target - dir;
    while p != cur as i64 && (0..n).contains(&p) && skip(p as usize) {
        p -= dir;
    }
    if (0..n).contains(&p) { p as usize } else { cur }
}

#[cfg(test)]
mod step_tests {
    use super::{compare_grid, compare_row_target, next_to_add, return_mode, step_skipping, zoom_action, CmpZoom, Mode, MAX_COMPARE};

    #[test]
    fn compare_adds_next_in_order() {
        let view = [10, 11, 12, 13, 14];
        assert_eq!(next_to_add(&view, &[10, 11]), Some(12));
        // nach dem hintersten Bild, Lücken davor bleiben
        assert_eq!(next_to_add(&view, &[10, 12]), Some(13));
        // am Ende: das nächste davor
        assert_eq!(next_to_add(&view, &[12, 13, 14]), Some(11));
        assert_eq!(next_to_add(&view, &[10, 11, 12, 13, 14]), None);
        assert_eq!(next_to_add(&[1, 2], &[1, 2]), None);
    }

    #[test]
    fn compare_zoom_toggles() {
        assert_eq!(zoom_action(false, None, CmpZoom::Center), Some(CmpZoom::Center));
        assert_eq!(zoom_action(true, Some(CmpZoom::Center), CmpZoom::Center), None);
        // von Mitte direkt auf Fokuspunkte und zurück
        assert_eq!(zoom_action(true, Some(CmpZoom::Center), CmpZoom::Focus), Some(CmpZoom::Focus));
        assert_eq!(zoom_action(true, Some(CmpZoom::Focus), CmpZoom::Center), Some(CmpZoom::Center));
        // mit der Maus gezoomt: Leertaste passt ein
        assert_eq!(zoom_action(true, None, CmpZoom::Center), None);
        // eingepasst, aber noch alter Zustand gemerkt: zoomen
        assert_eq!(zoom_action(false, Some(CmpZoom::Focus), CmpZoom::Focus), Some(CmpZoom::Focus));
    }

    #[test]
    fn compare_grid_fits_count() {
        let (w, h) = (1900.0, 1000.0);
        assert_eq!(compare_grid(2, w, h, 30.0), (2, 1));
        assert_eq!(compare_grid(4, w, h, 30.0), (2, 2));
        assert_eq!(compare_grid(6, w, h, 30.0), (3, 2));
        assert_eq!(compare_grid(MAX_COMPARE, w, h, 30.0), (3, 3));
        // jedes Bild hat ein Feld, keine leere Zeile/Spalte
        for n in 2..=MAX_COMPARE {
            let (c, r) = compare_grid(n, w, h, 30.0);
            assert!(c * r >= n && (c - 1) * r < n && c * (r - 1) < n, "{n}: {c}×{r}");
        }
        // hochkant: untereinander
        assert_eq!(compare_grid(2, 600.0, 1400.0, 30.0), (1, 2));
    }

    #[test]
    fn compare_rows() {
        // 6 Bilder als 3 × 2
        assert_eq!(compare_row_target(1, 6, 3, 1), Some(4));
        assert_eq!(compare_row_target(4, 6, 3, -1), Some(1));
        assert_eq!(compare_row_target(4, 6, 3, 1), None);
        assert_eq!(compare_row_target(1, 6, 3, -1), None);
        // 5 Bilder als 3 × 2: unter dem dritten steht keins, also das letzte
        assert_eq!(compare_row_target(2, 5, 3, 1), Some(4));
        // eine Reihe
        assert_eq!(compare_row_target(0, 3, 3, 1), None);
    }

    #[test]
    fn compare_returns_to_origin() {
        assert_eq!(return_mode(Mode::Grid), Mode::Grid);
        assert_eq!(return_mode(Mode::Loupe), Mode::Loupe);
        assert_eq!(return_mode(Mode::Compare), Mode::Loupe);
    }

    #[test]
    fn skips_rejected_in_both_directions() {
        // 0 1 2 3 4 5, abgelehnt: 1, 2, 5
        let skip = |p: usize| matches!(p, 1 | 2 | 5);
        assert_eq!(step_skipping(0, 6, 1, skip), 3);
        assert_eq!(step_skipping(3, 6, -1, skip), 0);
        assert_eq!(step_skipping(3, 6, 1, skip), 4);
        // am Ende nur Abgelehnte: stehen bleiben
        assert_eq!(step_skipping(4, 6, 1, skip), 4);
        // Ende-Taste: letzte nicht abgelehnte
        assert_eq!(step_skipping(0, 6, 6, skip), 4);
        // Pos1 von einem abgelehnten Bild aus
        assert_eq!(step_skipping(5, 6, -6, skip), 0);
    }
}
