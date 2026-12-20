//! Tastenkürzel aller Ansichten (Galerie, Einzelbild, Vergleich).

use eframe::egui::{self, Key, Modifiers};
use fotocore::tr;
use fotocore::xmp::{ColorLabel, Labels, Pick};

use super::nav::CmpZoom;
use super::{App, Mode, View};

impl App {
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        // Strg+Z: letzte Änderung rückgängig (überall, nur nicht beim Tippen oder Bearbeiten)
        if !ctx.egui_wants_keyboard_input()
            && self.edit_ask.is_none()
            && !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z))
        {
            self.undo_last();
            return;
        }
        if self.mode.is_tab() {
            // Die Reiter „Personen“ und „Duplikate“ haben eigene Tasten; nur G führt zur Galerie
            // (nicht beim Tippen in ein Feld oder mit offenem Menü/Fenster)
            if !ctx.egui_wants_keyboard_input()
                && !egui::Popup::is_any_open(ctx)
                && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::G))
            {
                self.mode = Mode::Grid;
            }
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.filter_bar = !self.filter_bar;
        }
        if ctx.egui_wants_keyboard_input()
            || self.event_dialog.is_some()
            || self.exif_dialog.is_some()
            || self.folder_dialog.is_some()
            || self.face_off.is_some()
            || self.album_dialog.is_some()
            || self.purge_dialog.is_some()
            || self.resort.is_some()
            || self.mark_folder.is_some()
            || self.move_dialog.is_some()
            || self.purge_job.is_some()
            || self.purge_report.is_some()
            || self.batch_edit.is_some()
            || self.repair.is_some()
        {
            return;
        }
        // ? (auf deutscher Tastatur Umschalt+ß) und F1 öffnen/schließen die Hilfe
        let question = ctx.input_mut(|i| {
            let k = i.consume_key(Modifiers::SHIFT, Key::Questionmark) | i.consume_key(Modifiers::NONE, Key::Questionmark);
            k | i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "?"))
        });
        if question {
            self.toggle_help(fotocore::help_window::Tab::Shortcuts);
            return;
        }
        if self.help.open {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape) | i.consume_key(Modifiers::NONE, Key::F1)) {
                self.help.open = false;
            }
            return;
        }
        // Bearbeitung im Einzelbild (K, beim Zuschneiden Enter/Esc/H/[ ]/X, Strg+S)
        if self.photo_edit_keys(ctx) {
            return;
        }
        const KEYS: [Key; 39] = [
            Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::X, Key::P, Key::Z, Key::U, Key::D, Key::Space,
            Key::C, Key::R, Key::A, Key::F, Key::N, Key::G, Key::L, Key::Enter, Key::Escape, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp,
            Key::ArrowDown, Key::Home, Key::End, Key::PageUp, Key::PageDown, Key::F1, Key::Plus, Key::Minus, Key::M,
            Key::Num6, Key::Num7, Key::Num8, Key::Num9, Key::I, Key::B,
        ];
        // Tasten mit ihren tatsächlichen Modifikatoren übernehmen (in Reihenfolge, mit
        // Wiederholung). `consume_key(Modifiers::NONE, …)` ignoriert eine zusätzlich
        // gedrückte Umschalttaste – Umschalt+Pfeil kam so nie als Umschalt an.
        // Strg+A: alles auswählen (vor den übrigen Tasten, sonst schaltete es „Auto-Weiter“ um)
        if self.mode == Mode::Grid && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            self.selected = self.view.iter().copied().collect();
        }
        let mut pressed: Vec<(Key, Modifiers)> = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } if KEYS.contains(key) && !modifiers.alt => {
                    pressed.push((*key, *modifiers));
                    false
                }
                _ => true,
            });
        });
        for (k, m) in pressed {
            // Video in der Einzelansicht: Leertaste, M, L wie im fotoViewer
            if m == Modifiers::NONE && self.video_key(ctx, k) {
                continue;
            }
            let shift = m.shift;
            let ctrl = m.command;
            match k {
                Key::Num0 => self.set_rating(0),
                Key::Num1 => self.set_rating(1),
                Key::Num2 => self.set_rating(2),
                Key::Num3 => self.set_rating(3),
                Key::Num4 => self.set_rating(4),
                Key::Num5 => self.set_rating(5),
                Key::Num6 => self.set_color(ColorLabel::Red),
                Key::Num7 => self.set_color(ColorLabel::Yellow),
                Key::Num8 => self.set_color(ColorLabel::Green),
                Key::Num9 => self.set_color(ColorLabel::Blue),
                Key::X => self.toggle_pick(Pick::Rejected),
                Key::P | Key::Z => self.toggle_pick(Pick::Accepted),
                Key::U => self.apply(false, |_| Box::new(|l: &mut Labels| l.pick = Pick::None)),
                Key::D => self.toggle_delete(),
                // Vergleich: Leertaste alle gemeinsam auf die Mitte, Strg+Leertaste jedes auf seinen Fokuspunkt
                Key::Space if self.mode == Mode::Compare => self.compare_zoom(if ctrl { CmpZoom::Focus } else { CmpZoom::Center }),
                Key::Space => self.toggle_zoom(),
                // Umschalt+C: alle Fotos der Serie vergleichen
                Key::C if shift => self.compare_series(),
                Key::C => {
                    if self.mode == Mode::Compare {
                        self.leave_compare();
                    } else {
                        self.enter_compare();
                    }
                }
                Key::R => {
                    self.raw_mode = !self.raw_mode;
                    let video = self.current().is_some_and(|g| g.video_still().is_some());
                    let text = match (video, self.raw_mode) {
                        (true, true) => tr!("Ansicht: PNG (Standbild statt Video)"),
                        (true, false) => tr!("Ansicht: Video"),
                        (false, true) => tr!("Ansicht: RAF (eingebettetes JPEG)"),
                        (false, false) => tr!("Ansicht: JPG"),
                    };
                    self.set_status(text, false);
                }
                Key::A => {
                    self.settings.auto_advance = !self.settings.auto_advance;
                    self.settings.save();
                    self.set_status(if self.settings.auto_advance { tr!("Auto-Weiter an") } else { tr!("Auto-Weiter aus") }, false);
                }
                Key::F => {
                    self.settings.show_focus = !self.settings.show_focus;
                    self.settings.save();
                }
                Key::I => {
                    self.settings.show_info = !self.settings.show_info;
                    self.settings.save();
                }
                Key::B => {
                    self.settings.show_filmstrip = !self.settings.show_filmstrip;
                    self.settings.save();
                    self.set_status(if self.settings.show_filmstrip { tr!("Filmstreifen an") } else { tr!("Filmstreifen aus") }, false);
                }
                Key::N => {
                    self.settings.show_faces = !self.settings.show_faces;
                    self.settings.save();
                    self.set_status(if self.settings.show_faces { tr!("Personen im Einzelbild an") } else { tr!("Personen im Einzelbild aus") }, false);
                }
                Key::L => {
                    self.linked = !self.linked;
                    self.set_status(if self.linked { tr!("Vergleich: Zoom/Schwenken synchron") } else { tr!("Vergleich: unabhängig") }, false);
                }
                Key::G => self.mode = Mode::Grid,
                // Aus „Personen“ geöffnetes Einzelbild: Enter und Esc führen dorthin zurück (auch gezoomt)
                Key::Enter | Key::Escape if self.mode == Mode::Loupe && self.loupe_from_persons => {
                    self.loupe_from_persons = false;
                    self.loupe_view = View::default();
                    self.mode = Mode::Persons;
                }
                Key::Enter => {
                    self.mode = match self.mode {
                        Mode::Grid => Mode::Loupe,
                        Mode::Loupe => Mode::Grid,
                        Mode::Compare => {
                            self.leave_compare();
                            Mode::Loupe
                        }
                        Mode::Persons => Mode::Persons,
                        Mode::Duplicates => Mode::Duplicates,
                        Mode::Activity => Mode::Activity,
                    }
                }
                Key::Escape => match self.mode {
                    Mode::Compare => self.leave_compare(),
                    // Esc verlässt das Einzelbild sofort, auch gezoomt (Zoom zurück: Leertaste oder Doppelklick)
                    Mode::Loupe => {
                        self.loupe_view = View::default();
                        self.mode = Mode::Grid;
                    }
                    _ => self.mode = Mode::Grid,
                },
                Key::F1 => self.toggle_help(fotocore::help_window::Tab::Shortcuts),
                Key::Plus | Key::Minus => {
                    let f = if k == Key::Plus { 1.15 } else { 1.0 / 1.15 };
                    if self.mode == Mode::Grid {
                        self.settings.thumb_size = (self.settings.thumb_size * f).clamp(100.0, 420.0);
                        self.settings.save();
                    }
                }
                // Vergleich: Strg/Umschalt+→ nimmt das nächste Bild dazu, Strg/Umschalt+← das letzte weg
                Key::ArrowRight if self.mode == Mode::Compare && (ctrl || shift) => self.compare_add(),
                Key::ArrowLeft if self.mode == Mode::Compare && (ctrl || shift) => self.compare_remove(),
                Key::ArrowLeft | Key::ArrowRight if self.mode == Mode::Compare => {
                    let n = self.cmp_items.len();
                    self.cmp_active = if k == Key::ArrowLeft { (self.cmp_active + n - 1) % n } else { (self.cmp_active + 1) % n };
                }
                // Vergleich: ↑/↓ wechselt die Reihe, mit Umschalt/Strg wird das aktive Bild getauscht
                Key::ArrowUp | Key::ArrowDown if self.mode == Mode::Compare => {
                    let d = if k == Key::ArrowUp { -1 } else { 1 };
                    if shift || ctrl { self.compare_step(d) } else { self.compare_vertical(d) }
                }
                Key::ArrowLeft => self.nav(-1, ctrl, shift),
                Key::ArrowRight => self.nav(1, ctrl, shift),
                Key::ArrowUp if self.mode == Mode::Grid => self.nav_rows(-1, ctrl, shift),
                Key::ArrowDown if self.mode == Mode::Grid => self.nav_rows(1, ctrl, shift),
                Key::PageUp if self.mode == Mode::Grid => self.nav_rows(-4, ctrl, shift),
                Key::PageDown if self.mode == Mode::Grid => self.nav_rows(4, ctrl, shift),
                Key::ArrowUp => self.nav(-1, ctrl, shift),
                Key::ArrowDown => self.nav(1, ctrl, shift),
                // Einzelbild: Bild auf/ab zoomt eine Stufe ein/aus (wie die Zoomknöpfe)
                Key::PageUp | Key::PageDown if self.mode == Mode::Loupe => self.key_zoom = Some(k == Key::PageUp),
                Key::PageUp => self.nav(-(self.grid_cols as i64) * 4, ctrl, shift),
                Key::PageDown => self.nav(self.grid_cols as i64 * 4, ctrl, shift),
                Key::Home => self.nav(-(self.view.len() as i64), ctrl, shift),
                Key::End => self.nav(self.view.len() as i64, ctrl, shift),
                _ => {}
            }
        }
    }
}
