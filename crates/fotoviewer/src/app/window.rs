//! Fensterverhalten: Minimalansicht (nur das Bild, ohne Leisten und Fensterrahmen) und
//! „Immer im Vordergrund“.
//!
//! Ohne Rahmen gibt es keine Titelleiste mehr. Deshalb verschiebt Ziehen am eingepassten Bild
//! das Fenster, und die Ränder ändern seine Größe. Beides gilt nur bis zum Beenden: Ein Fenster,
//! das nach dem nächsten Doppelklick auf ein Bild ungefragt alles verdeckt, wäre lästig.

use super::*;
use eframe::egui::viewport::{ResizeDirection, WindowLevel};

/// Breite des Rands (Punkte), an dem sich das rahmenlose Fenster ziehen lässt.
const EDGE: f32 = 6.0;
/// Kleinste Fenstergröße mit Leisten (wie in `main.rs`) und in der Minimalansicht.
const MIN_NORMAL: Vec2 = vec2(480.0, 320.0);
const MIN_MINIMAL: Vec2 = vec2(240.0, 160.0);

/// Aufrufparameter für ein weiteres Fenster: normale Größe statt maximiert, sonst läge es genau
/// über dem ersten.
pub(crate) const FLAG_WINDOW: &str = "--window";
/// Aufrufparameter: über allen anderen Fenstern starten.
pub(crate) const FLAG_ON_TOP: &str = "--on-top";

/// Aufrufparameter für `path` in einem neuen Fenster.
fn new_window_args(path: &Path, on_top: bool, test_mode: bool) -> Vec<std::ffi::OsString> {
    let mut args = vec![path.as_os_str().to_owned(), FLAG_WINDOW.into()];
    if on_top {
        args.push(FLAG_ON_TOP.into());
    }
    if test_mode {
        args.push(fotocore::testmode::FLAG.into());
    }
    args
}

/// Rand oder Ecke des Fensters unter `p`.
fn edge_at(r: Rect, p: Pos2) -> Option<ResizeDirection> {
    if !r.contains(p) {
        return None;
    }
    let (w, e) = (p.x < r.left() + EDGE, p.x > r.right() - EDGE);
    let (n, s) = (p.y < r.top() + EDGE, p.y > r.bottom() - EDGE);
    Some(match (n, s, w, e) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (true, _, _, true) => ResizeDirection::NorthEast,
        (_, true, true, _) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::North,
        (_, true, ..) => ResizeDirection::South,
        (_, _, true, _) => ResizeDirection::West,
        (_, _, _, true) => ResizeDirection::East,
        _ => return None,
    })
}

impl App {
    pub(super) fn set_minimal(&mut self, ctx: &egui::Context, on: bool) {
        if on == self.minimal {
            return;
        }
        self.minimal = on;
        self.video.bar_hidden = on;
        if on {
            // Infozeile zunächst aus; mit I lässt sie sich auch hier einblenden
            self.info_before = std::mem::replace(&mut self.show_info, false);
            self.status(tr!("Minimalansicht – Strg+M oder Esc zeigt die Leisten wieder"), false);
        } else {
            self.show_info |= self.info_before;
        }
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(if on { MIN_MINIMAL } else { MIN_NORMAL }));
        ctx.send_viewport_cmd(ViewportCommand::Decorations(!on));
    }

    pub(super) fn set_on_top(&mut self, ctx: &egui::Context, on: bool) {
        if on == self.on_top {
            return;
        }
        self.on_top = on;
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if on { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal }));
        self.status(if on { tr!("Fenster bleibt im Vordergrund (Strg+T)") } else { tr!("Fenster nicht mehr im Vordergrund") }, false);
    }

    /// Bild oder Video in einem weiteren fotoViewer öffnen. Liegt dieses Fenster im Vordergrund,
    /// gilt das auch für das neue – sonst erschiene es unsichtbar dahinter.
    pub(super) fn open_new_window(&mut self, path: &Path) {
        // Ein Video soll nicht in beiden Fenstern gleichzeitig zu hören sein
        self.video.pause();
        let args = new_window_args(path, self.on_top, fotocore::testmode::active());
        if let Err(e) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn()) {
            self.status(tr!("Neues Fenster nicht möglich: {e}", e), true);
        }
    }

    /// Menüeintrag „In neuem Fenster öffnen“ (Galerie und Einzelbild).
    pub(super) fn new_window_item(&mut self, ui: &mut egui::Ui, path: &Path) {
        if ui.button(tr!("In neuem Fenster öffnen (Strg+Enter)")).on_hover_text(tr!("Öffnet einen weiteren fotoViewer mit diesem Bild oder Video; dieses Fenster bleibt, wie es ist")).clicked() {
            self.open_new_window(path);
            ui.close();
        }
    }

    /// Strg+M und Strg+T (Einzelbild, Galerie und leeres Fenster).
    pub(super) fn window_keys(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::M)) {
            self.set_minimal(ctx, !self.minimal);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::T)) {
            self.set_on_top(ctx, !self.on_top);
        }
    }

    /// Esc: erst Vollbild, dann Minimalansicht verlassen. `false` = beides war schon aus.
    pub(super) fn leave_special_view(&mut self, ctx: &egui::Context) -> bool {
        if self.fullscreen {
            self.fullscreen = false;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        } else if self.minimal {
            self.set_minimal(ctx, false);
        } else {
            return false;
        }
        true
    }

    /// Einträge für Kontextmenü und „Einstellungen“.
    pub(super) fn window_menu_items(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut minimal = self.minimal;
        if ui
            .checkbox(&mut minimal, tr!("Minimalansicht (Strg+M)"))
            .on_hover_text(tr!("Nur das Bild zeigen, ohne Leisten und Fensterrahmen. Ziehen am Bild verschiebt das Fenster, die Ränder ändern die Größe."))
            .clicked()
        {
            self.set_minimal(&ctx, minimal);
            ui.close();
        }
        let mut on_top = self.on_top;
        if ui.checkbox(&mut on_top, tr!("Immer im Vordergrund (Strg+T)")).on_hover_text(tr!("Fenster über allen anderen Fenstern halten, bis du es abschaltest oder fotoViewer schließt")).clicked() {
            self.set_on_top(&ctx, on_top);
            ui.close();
        }
    }

    /// Minimalansicht: Ziehen an der Bildfläche verschiebt das Fenster (`movable`: das Bild
    /// selbst lässt sich gerade nicht verschieben, ist also eingepasst).
    pub(super) fn drag_window(&self, ctx: &egui::Context, resp: &egui::Response, movable: bool) {
        if !self.minimal || self.fullscreen || !movable || !resp.drag_started_by(egui::PointerButton::Primary) {
            return;
        }
        let at_edge = ctx.input(|i| i.pointer.press_origin()).is_some_and(|p| edge_at(ctx.content_rect(), p).is_some());
        if !at_edge {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
    }

    /// Minimalansicht: Größe an den Fensterrändern ändern (am Ende des Frames aufrufen, damit
    /// der Mauszeiger gewinnt).
    pub(super) fn resize_edges(&self, ctx: &egui::Context) {
        if !self.minimal || self.fullscreen || ctx.input(|i| i.viewport().maximized == Some(true)) {
            return;
        }
        let (pos, pressed, down) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.any_down()));
        let Some(p) = pos.filter(|_| pressed || !down) else { return };
        // Menüs und Dialoge am Rand gehen vor
        if ctx.layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background) {
            return;
        }
        let Some(dir) = edge_at(ctx.content_rect(), p) else { return };
        ctx.set_cursor_icon(match dir {
            ResizeDirection::North | ResizeDirection::South => egui::CursorIcon::ResizeVertical,
            ResizeDirection::East | ResizeDirection::West => egui::CursorIcon::ResizeHorizontal,
            ResizeDirection::NorthWest | ResizeDirection::SouthEast => egui::CursorIcon::ResizeNwSe,
            ResizeDirection::NorthEast | ResizeDirection::SouthWest => egui::CursorIcon::ResizeNeSw,
        });
        if pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_for_new_window() {
        let p = Path::new(r"C:\Fotos\Bild mit Leerzeichen.JPG");
        assert_eq!(new_window_args(p, false, false), [p.as_os_str(), FLAG_WINDOW.as_ref()]);
        assert_eq!(new_window_args(p, true, true), [p.as_os_str(), FLAG_WINDOW.as_ref(), FLAG_ON_TOP.as_ref(), fotocore::testmode::FLAG.as_ref()]);
    }

    #[test]
    fn edges_and_corners() {
        let r = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0));
        assert_eq!(edge_at(r, pos2(200.0, 150.0)), None);
        assert_eq!(edge_at(r, pos2(2.0, 150.0)), Some(ResizeDirection::West));
        assert_eq!(edge_at(r, pos2(398.0, 150.0)), Some(ResizeDirection::East));
        assert_eq!(edge_at(r, pos2(200.0, 2.0)), Some(ResizeDirection::North));
        assert_eq!(edge_at(r, pos2(200.0, 298.0)), Some(ResizeDirection::South));
        assert_eq!(edge_at(r, pos2(2.0, 2.0)), Some(ResizeDirection::NorthWest));
        assert_eq!(edge_at(r, pos2(398.0, 2.0)), Some(ResizeDirection::NorthEast));
        assert_eq!(edge_at(r, pos2(2.0, 298.0)), Some(ResizeDirection::SouthWest));
        assert_eq!(edge_at(r, pos2(398.0, 298.0)), Some(ResizeDirection::SouthEast));
        assert_eq!(edge_at(r, pos2(500.0, 150.0)), None);
    }
}
