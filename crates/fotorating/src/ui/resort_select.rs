//! Mehrfachauswahl in der Konfliktliste von „Ordner umsortieren“. Bedienung wie in der
//! Galerie (`nav::set_cur`/`move_to`): Klick markiert eine Zeile, Strg+Klick nimmt dazu bzw.
//! weg, Umschalt+Klick markiert den Bereich ab dem Anker; Pfeil hoch/runter bewegt den Fokus,
//! mit Umschalt wächst der Bereich, mit Strg kommt die Zeile zur Markierung dazu.
//! Positionen zählen in der angezeigten Konfliktliste (nicht in `Plan::items`).

use std::collections::BTreeSet;

#[derive(Debug, Clone, Default)]
pub(super) struct ListSel {
    /// Zeile mit dem Tastaturfokus
    pub cur: Option<usize>,
    /// Ausgangspunkt für Umschalt-Bereiche
    anchor: Option<usize>,
    pub set: BTreeSet<usize>,
}

impl ListSel {
    /// Klick auf Zeile `pos`.
    pub fn click(&mut self, pos: usize, ctrl: bool, shift: bool) {
        if shift {
            let a = self.anchor.or(self.cur).unwrap_or(pos);
            self.set = (a.min(pos)..=a.max(pos)).collect();
        } else if ctrl {
            if !self.set.insert(pos) {
                self.set.remove(&pos);
            }
            self.anchor = Some(pos);
        } else {
            self.set = BTreeSet::from([pos]);
            self.anchor = Some(pos);
        }
        self.cur = Some(pos);
    }

    /// Pfeiltaste: Fokus um `delta` Zeilen bewegen (in `0..len`).
    pub fn step(&mut self, delta: i64, len: usize, ctrl: bool, shift: bool) {
        if len == 0 {
            return;
        }
        let new = match self.cur {
            Some(c) => (c as i64 + delta).clamp(0, len as i64 - 1) as usize,
            None if delta < 0 => len - 1,
            None => 0,
        };
        if ctrl && !shift {
            // Strg: zur Markierung dazu, neuer Anker
            self.set.insert(new);
            self.anchor = Some(new);
            self.cur = Some(new);
        } else {
            if shift && self.anchor.is_none() {
                self.anchor = self.cur.or(Some(new));
            }
            self.click(new, false, shift);
        }
    }

    pub fn select_all(&mut self, len: usize) {
        self.set = (0..len).collect();
        if self.cur.is_none() && len > 0 {
            self.cur = Some(0);
            self.anchor = Some(0);
        }
    }

    pub fn clear(&mut self) {
        self.set.clear();
    }

    pub fn contains(&self, pos: usize) -> bool {
        self.set.contains(&pos)
    }

    /// Zeilen, auf die Knöpfe und Tasten wirken: die markierten, sonst die mit Fokus.
    pub fn targets(&self) -> Vec<usize> {
        if self.set.is_empty() { self.cur.into_iter().collect() } else { self.set.iter().copied().collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &ListSel) -> Vec<usize> {
        s.set.iter().copied().collect()
    }

    #[test]
    fn klick_strg_umschalt() {
        let mut s = ListSel::default();
        s.click(2, false, false);
        assert_eq!(v(&s), [2]);
        s.click(5, true, false);
        assert_eq!(v(&s), [2, 5]);
        s.click(2, true, false);
        assert_eq!(v(&s), [5], "Strg+Klick nimmt wieder weg");
        // Anker ist jetzt 2 (letzter Strg+Klick), Umschalt markiert den Bereich
        s.click(4, false, true);
        assert_eq!(v(&s), [2, 3, 4]);
        s.click(0, false, true);
        assert_eq!(v(&s), [0, 1, 2], "Bereich immer ab dem Anker");
        s.click(3, false, false);
        assert_eq!((v(&s), s.cur), (vec![3], Some(3)));
    }

    #[test]
    fn pfeiltasten() {
        let mut s = ListSel::default();
        s.step(1, 6, false, false);
        assert_eq!((v(&s), s.cur), (vec![0], Some(0)), "ohne Fokus beginnt Pfeil runter oben");
        s.step(1, 6, false, true);
        s.step(1, 6, false, true);
        assert_eq!(v(&s), [0, 1, 2]);
        s.step(-1, 6, false, true);
        assert_eq!(v(&s), [0, 1], "Umschalt+Pfeil zurück verkleinert");
        // Strg+Pfeil nimmt dazu und setzt den Anker neu
        s.step(1, 6, true, false);
        s.step(1, 6, true, false);
        assert_eq!((v(&s), s.cur), (vec![0, 1, 2, 3], Some(3)));
        s.step(10, 6, false, false);
        assert_eq!((v(&s), s.cur), (vec![5], Some(5)), "am Ende begrenzt");
        let mut e = ListSel::default();
        e.step(-1, 4, false, false);
        assert_eq!(e.cur, Some(3), "Pfeil hoch ohne Fokus beginnt unten");
        e.step(1, 0, false, false);
        assert_eq!(e.cur, Some(3));
    }

    #[test]
    fn ziele_und_alles() {
        let mut s = ListSel::default();
        assert!(s.targets().is_empty());
        s.select_all(4);
        assert_eq!(s.targets(), [0, 1, 2, 3]);
        s.clear();
        assert_eq!(s.targets(), [0], "ohne Markierung wirkt die Zeile mit Fokus");
        assert!(!s.contains(0));
    }
}
