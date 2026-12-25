//! Filter nach Aufnahmedaten und Bildqualität (Felder aus `fotocore::filter`): je Gruppe
//! ein Menü („+ Aufnahmedaten“, „+ Bildqualität“, „+ Schärfe“ …) in der Filterleiste, aktive Bedingungen als Chips (Klick = ändern,
//! × = entfernen) und der Dialog zum Bearbeiten einer Bedingung (Bereichsregler,
//! Auswahlliste bzw. Ja/Nein). Neue Felder aus anderen Modulen erscheinen hier von selbst.
//!
//! Screenshot-Hook `FOTORATING_FILTER_SHOTS=<ordner>`: setzt Beispielbedingungen, nimmt
//! Filterleiste mit Chips, Bereichs- und Auswahl-Dialog, das offene Menü „+ Stichwort“
//! (zuletzt verwendet / am häufigsten, dann mit Suchtext), „+ Person“, das offene Menü
//! „+ Schärfe“, den Auswahl-Dialog „Motiv“ und den Bereichsdialog
//! „Kopfdrehung“ auf und beendet das Programm.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Margin, RichText};
use fotocore::filter::{self, Cond, Field, Kind};
use fotocore::theme::{font, radius, space};
use fotocore::{i18n, tr};

use super::App;
use crate::style as st;

/// Kennung in `picker_open`, mit der der Screenshot-Hook das Menü „+ Schärfe“ öffnet.
const MENU_SHOT: &str = "menu-bilddaten";

/// Bedingung, die gerade im Dialog bearbeitet wird.
pub(super) struct FieldEdit {
    field: &'static Field,
    /// Index in `query.conds` (bestehende Bedingung) oder neu
    index: Option<usize>,
    /// Zahlenbereich: Grenzen des Reglers und die beiden Seiten (an/aus, Wert, Text)
    bounds: Option<(f64, f64)>,
    use_min: bool,
    use_max: bool,
    min: f64,
    max: f64,
    min_text: String,
    max_text: String,
    /// Auswahl: vorhandene Werte (Text, Dateien) und die gewählten
    choices: Vec<(String, i64)>,
    selected: Vec<String>,
    search: String,
    /// Ja/Nein
    is: bool,
    /// Bedingung umkehren („nicht …“)
    not: bool,
    /// Trefferzahl für den Stand `count.0`
    count: Option<(Cond, Option<i64>)>,
    /// Zählung, die gerade im Hintergrund läuft (Bedingung, Ergebnis)
    counting: Option<(Cond, mpsc::Receiver<Option<i64>>)>,
    /// Zuletzt gesehene Bedingung und seit wann sie gilt – gezählt wird erst, wenn der
    /// Regler kurz stillsteht
    seen: Option<Cond>,
    seen_at: Instant,
    /// Werden noch Aufnahmedaten ausgelesen? (einmal beim Öffnen gezählt, nicht je Frame)
    exif_pending: bool,
}

impl FieldEdit {
    pub(super) fn new(app: &App, field: &'static Field, index: Option<usize>) -> FieldEdit {
        let conn = &app.lib.conn;
        let old = index.and_then(|i| app.query.conds.get(i)).cloned().unwrap_or_default();
        let bounds = match field.kind {
            Kind::Range { .. } => field.bounds(conn).unwrap_or_else(|e| {
                log::warn!("Filter {}: {e:#}", field.key);
                None
            }),
            _ => None,
        };
        let choices = match field.kind {
            Kind::Choice => field.choices(conn, 500).unwrap_or_default(),
            _ => Vec::new(),
        };
        let (lo, hi) = bounds.unwrap_or((0.0, 1.0));
        let (min, max) = (old.min.unwrap_or(lo), old.max.unwrap_or(hi));
        FieldEdit {
            field,
            index,
            bounds,
            // neue Bereichsbedingung: beide Seiten aktiv, Regler auf ganzem Bereich
            use_min: old.min.is_some() || index.is_none(),
            use_max: old.max.is_some() || index.is_none(),
            min,
            max,
            min_text: field.format(min),
            max_text: field.format(max),
            choices,
            selected: old.values.clone(),
            search: String::new(),
            is: old.is.unwrap_or(true),
            not: old.not,
            count: None,
            counting: None,
            seen: None,
            seen_at: Instant::now(),
            exif_pending: field.group == filter::GROUP_SHOOTING && fotocore::exif_values::pending_count(conn).unwrap_or(0) > 0,
        }
    }

    /// Bedingung nach dem Stand im Dialog (`None` = filtert nichts).
    fn cond(&self) -> Option<Cond> {
        let key = self.field.key;
        let c = match self.field.kind {
            Kind::Range { .. } => Cond::range(key, self.use_min.then_some(self.min), self.use_max.then_some(self.max)),
            Kind::Choice => Cond::one_of(key, self.selected.clone()),
            Kind::Bool { .. } => Cond::is(key, self.is),
        };
        Cond { not: self.not, ..c }.normalized()
    }
}

/// Aktiver Filter als Chip; gibt (ändern, entfernen, umkehren) zurück. Rechtsklick kehrt die
/// Bedingung um („nicht …“).
fn cond_chip(ui: &mut egui::Ui, text: &str, tip: &str, not: bool) -> (bool, bool, bool) {
    let (mut edit, mut remove, mut flip) = (false, false, false);
    // In der umbrechenden Suchleiste zusammenhalten: ein Frame allein bricht nie um
    let estimate = fotocore::ui_kit::small_button_width(ui, text) + fotocore::ui_kit::small_button_width(ui, "×") + 2.0 * space::S + space::XS;
    fotocore::ui_kit::keep_together(ui, text, estimate, |ui| egui::Frame::new()
        .fill(st::accent_alpha(46))
        .corner_radius(radius::PILL)
        .inner_margin(Margin::symmetric(space::S as i8, 1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            let r = ui.add(egui::Button::new(RichText::new(text).color(if not { st::WARNING } else { st::TEXT })).frame(false)).on_hover_text(tip);
            edit = r.clicked();
            r.context_menu(|ui| {
                let label = if not { tr!("Wieder normal (nicht umgekehrt)") } else { tr!("Umkehren (Fotos, auf die das nicht zutrifft)") };
                if ui.button(label).clicked() {
                    flip = true;
                    ui.close();
                }
            });
            remove = ui.add(egui::Button::new(RichText::new("×").color(st::MUTED)).frame(false)).on_hover_text(tr!("Bedingung entfernen")).clicked();
        }));
    (edit, remove, flip)
}

/// Tooltip zum Knopf einer Feldgruppe.
fn group_tip(group: &'static str) -> String {
    match group {
        filter::GROUP_SHOOTING => tr!("Nach Aufnahmedaten filtern: Blende, Belichtungszeit, ISO, Brennweite, Belichtungskorrektur, Kamera, Objektiv, Programm, Blitz").to_string(),
        filter::GROUP_FILES => tr!("Aufnahmen finden, bei denen RAW, JPG oder HEIF vorhanden ist oder fehlt").to_string(),
        filter::GROUP_QUALITY => tr!("Nach der Bildqualität filtern: Qualität gesamt und KI-Qualität").to_string(),
        filter::GROUP_SHARPNESS => tr!("Nach Schärfe filtern: gesamt, am Gesicht und am Fokuspunkt, Verwackelt, KI-Schärfe").to_string(),
        filter::GROUP_EXPOSURE => tr!("Nach Lichtern, Schatten, Helligkeit und Rauschen filtern").to_string(),
        filter::GROUP_SERIES => tr!("Nach Serien filtern: Bestes der Serie, Teil einer Serie, deutlich schlechter als die Serie, Rang und Größe").to_string(),
        filter::GROUP_SUBJECT => tr!("Nach erkannten Gesichtern filtern: Porträt, Personen, ohne Personen, größtes Gesicht, Anzahl, Kopfdrehung").to_string(),
        fotocore::quality_ai::GROUP_SCENE => tr!("Nach der Szene laut KI-Modell filtern: Landschaft, Tier, Essen …").to_string(),
        g => tr!("Nach {group} filtern", group = filter::group_title(g)),
    }
}

impl App {
    /// Chips der aktiven Bedingungen und je Gruppe ein Menü „+ …“ (in der Filterleiste).
    /// Gibt `true` zurück, wenn sich die Suche geändert hat.
    pub(super) fn ui_cond_filters(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let (mut edit, mut remove, mut flip) = (None, None, None);
        for (i, c) in self.query.conds.iter().enumerate() {
            let Some(f) = c.field() else { continue };
            let (e, r, n) = cond_chip(ui, &c.describe(), &tr!("{help} – klicken zum Ändern, Rechtsklick zum Umkehren", help = f.help_text()), c.not);
            if e {
                edit = Some((f, i));
            }
            if r {
                remove = Some(i);
            }
            if n {
                flip = Some(i);
            }
        }
        if let Some(i) = remove {
            self.query.conds.remove(i);
            changed = true;
        } else if let Some(i) = flip {
            self.query.conds[i].not = !self.query.conds[i].not;
            changed = true;
        }
        if let Some((f, i)) = edit {
            self.field_edit = Some(FieldEdit::new(self, f, Some(i)));
        }
        // Je Gruppe ein eigener Knopf („+ Aufnahmedaten“, „+ Schärfe“ …) statt eines langen Menüs
        let fields = filter::fields();
        let mut groups: Vec<&'static str> = Vec::new();
        for f in &fields {
            if !groups.contains(&f.group) {
                groups.push(f.group);
            }
        }
        let shot = self.picker_open.as_deref() == Some(MENU_SHOT);
        let mut open = None;
        let mut set: Option<(Cond, bool)> = None;
        for g in groups {
            let menu = ui
                .menu_button(tr!("+ {group}", group = filter::group_title(g)), |ui| {
                    ui.set_min_width(200.0);
                    for f in fields.iter().filter(|f| f.group == g) {
                        if g == filter::GROUP_FILES {
                            // Beide Seiten direkt im Menü, ohne Dialog; nochmals klicken hebt auf
                            for is in [true, false] {
                                let c = Cond::is(f.key, is);
                                let on = self.query.conds.contains(&c);
                                if ui.selectable_label(on, c.describe()).on_hover_text(f.help_text()).clicked() {
                                    set = Some((c, !on));
                                    ui.close();
                                }
                            }
                            continue;
                        }
                        if ui.button(f.title()).on_hover_text(f.help_text()).clicked() {
                            open = Some(*f);
                            ui.close();
                        }
                    }
                })
                .response
                .on_hover_text(group_tip(g));
            if shot && g == filter::GROUP_SHARPNESS {
                // Screenshot-Hook: Menü „+ Schärfe“ wie nach einem Klick öffnen
                self.picker_open = None;
                egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&menu));
            }
        }
        if let Some((c, on)) = set {
            // je Format nur eine Bedingung: „vorhanden“ ersetzt „fehlt“
            self.query.conds.retain(|x| x.field != c.field);
            if on {
                self.query.conds.push(c);
            }
            changed = true;
        }
        if let Some(f) = open {
            // gibt es schon eine Bedingung auf dieses Feld: die bearbeiten
            let idx = self.query.conds.iter().position(|c| c.field().is_some_and(|x| x.key == f.key));
            self.field_edit = Some(FieldEdit::new(self, f, idx));
        }
        changed
    }

    /// Anzahl Fotos (sichtbar), auf die die Suche mit dieser Bedingung passt – in einem eigenen Thread mit eigener (lesender)
    /// Verbindung: Die Zählung über die ganze Library dauert bis zu einer Sekunde und hat
    /// beim Ziehen eines Reglers das Fenster ruckeln lassen.
    fn spawn_count(&self, cond: &Cond, index: Option<usize>, ctx: &egui::Context) -> mpsc::Receiver<Option<i64>> {
        let (sql, args) = self.count_sql(cond, index);
        let path = self.lib.conn.path().map(PathBuf::from);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let n = path.and_then(|p| {
                let conn = rusqlite::Connection::open_with_flags(&p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
                    .map_err(|e| log::warn!("Filter zählen: {e:#}"))
                    .ok()?;
                let _ = conn.busy_timeout(Duration::from_secs(5));
                conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0)).map_err(|e| log::warn!("Filter zählen: {e:#}")).ok()
            });
            let _ = tx.send(n);
            ctx.request_repaint();
        });
        rx
    }

    /// SQL und Argumente für die Trefferzahl mit dieser Bedingung.
    fn count_sql(&self, cond: &Cond, index: Option<usize>) -> (String, Vec<String>) {
        let mut q = self.effective_query();
        match index {
            Some(i) if i < q.conds.len() => q.conds[i] = cond.clone(),
            _ => q.conds.push(cond.clone()),
        }
        let (c, args) = q.sql(true);
        let sql = format!(
            "SELECT COUNT(*) FROM (SELECT DISTINCT f.folder, f.stem FROM files f
               LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
               WHERE f.kind IN {} AND {c} AND {})",
            crate::db::PHOTO_KINDS,
            fotocore::hidden::visible_sql("f")
        );
        (sql, args)
    }

    /// Dialog zum Bearbeiten einer Bedingung.
    pub(super) fn ui_field_dialog(&mut self, ctx: &egui::Context) {
        self.run_filter_shots(ctx);
        let Some(mut d) = self.field_edit.take() else { return };
        // Trefferzahl im Hintergrund zählen: nur wenn sich die Bedingung geändert hat, erst
        // wenn sie kurz gleich bleibt (Regler ziehen), und immer nur eine Zählung zugleich
        let cond = d.cond();
        if let Some((c, rx)) = &d.counting {
            match rx.try_recv() {
                Ok(n) => {
                    d.count = Some((c.clone(), n));
                    d.counting = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => d.counting = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if d.seen != cond {
            d.seen = cond.clone();
            d.seen_at = Instant::now();
        }
        if let Some(c) = &cond
            && d.count.as_ref().is_none_or(|(old, _)| old != c)
            && d.counting.is_none()
        {
            let wait = if d.count.is_none() { Duration::ZERO } else { Duration::from_millis(250) };
            let since = d.seen_at.elapsed();
            if since >= wait {
                d.counting = Some((c.clone(), self.spawn_count(c, d.index, ctx)));
            } else {
                ctx.request_repaint_after(wait - since);
            }
        }
        let (mut apply, mut cancel, mut remove) = (false, false, false);
        let f = d.field;
        fotocore::ui_kit::dialog(ctx, "filter-field", 460.0, false, |ui| {
            ui.label(RichText::new(tr!("Filter: {f}", f = f.title())).font(st::semibold(font::HEADING)));
            ui.label(RichText::new(f.help_text()).color(st::MUTED));
            ui.add_space(space::M);
            match f.kind {
                Kind::Range { log, .. } => range_editor(ui, &mut d, log),
                Kind::Choice => choice_editor(ui, &mut d),
                Kind::Bool { yes, no } => {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut d.is, true, i18n::t(yes));
                        ui.radio_value(&mut d.is, false, i18n::t(no));
                    });
                }
            }
            // Ja/Nein hat schon beide Seiten; sonst „nicht …“ zum Ausschließen
            if !matches!(f.kind, Kind::Bool { .. }) {
                ui.add_space(space::S);
                ui.checkbox(&mut d.not, tr!("Umkehren: Fotos, auf die das nicht zutrifft")).on_hover_text(tr!(
                    "Z. B. alle Fotos außer mit diesem Objektiv. Fotos ohne Angabe (etwa ohne Objektivdaten) passen dann auch."
                ));
            }
            ui.add_space(space::M);
            let shown = match (&cond, &d.count) {
                (None, _) => RichText::new(tr!("Noch keine Bedingung gewählt")).color(st::FAINT),
                (Some(c), Some((old, Some(n)))) if old == c => RichText::new(tr!("{n} Aufnahmen passen (in der ganzen Bibliothek, mit den übrigen Filtern)", n = fotocore::count_text(*n as u64))).color(st::MUTED),
                (Some(_), Some((_, Some(n)))) => RichText::new(tr!("{n} Aufnahmen passen … wird neu gezählt", n = fotocore::count_text(*n as u64))).color(st::FAINT),
                (Some(_), _) if d.counting.is_some() || d.count.is_none() => RichText::new(tr!("Wird gezählt …")).color(st::FAINT),
                _ => RichText::new("").color(st::MUTED),
            };
            ui.label(shown);
            if d.exif_pending {
                ui.label(
                    RichText::new(tr!("Aufnahmedaten werden im Hintergrund noch für ältere Fotos ausgelesen – die Trefferzahl wächst noch."))
                        .font(st::body(font::SMALL))
                        .color(st::FAINT),
                );
            }
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.add_enabled(cond.is_some(), egui::Button::new(RichText::new(tr!("Übernehmen")).strong())).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) && cond.is_some() {
                    apply = true;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
                if d.index.is_some() && ui.button(tr!("Bedingung entfernen")).clicked() {
                    remove = true;
                }
            });
        });
        if apply && let Some(c) = cond {
            match d.index {
                Some(i) if i < self.query.conds.len() => self.query.conds[i] = c,
                _ => self.query.conds.push(c),
            }
            self.filter_bar = true;
            self.query_dirty = Some(Instant::now());
        } else if remove {
            if let Some(i) = d.index.filter(|i| *i < self.query.conds.len()) {
                self.query.conds.remove(i);
                self.query_dirty = Some(Instant::now());
            }
        } else if !cancel {
            self.field_edit = Some(d);
        }
    }

    /// Screenshot-Hook `FOTORATING_FILTER_SHOTS=<ordner>` (siehe Modul-Doku): Beispiel-
    /// bedingungen auf vorhandene Werte, dann Filterleiste, Bereichsdialog und Auswahldialog.
    fn run_filter_shots(&mut self, ctx: &egui::Context) {
        use std::sync::Mutex;
        static STATE: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_FILTER_SHOTS").map(PathBuf::from) else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let (step, at) = st.get_or_insert((0, Instant::now()));
        let t = at.elapsed();
        let shot = |name: &str| {
            let path = dir.join(format!("{name}.png"));
            let _ = std::fs::create_dir_all(&dir);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                match image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path)) {
                    Some(Ok(())) => log::info!("Bildschirmfoto {}", path.display()),
                    other => log::warn!("Bildschirmfoto {}: {other:?}", path.display()),
                }
            });
        };
        let next = |step: &mut u32, at: &mut Instant| {
            *step += 1;
            *at = Instant::now();
        };
        match *step {
            // Daten liegen im Test frisch vor: einmal alle Aufnahmedaten auslesen
            0 if t > Duration::from_secs(3) => {
                let mut failed = Default::default();
                let cancel = std::sync::atomic::AtomicBool::new(false);
                while fotocore::exif_values::step(&self.lib, 200, &mut failed, &cancel).unwrap_or(0) > 0 {}
                let conn = &self.lib.conn;
                let mut conds = Vec::new();
                if let Some(f) = filter::field("aperture")
                    && let Ok(Some((lo, hi))) = f.bounds(conn)
                {
                    conds.push(Cond::range("aperture", Some(lo), Some(lo.max((lo + hi) / 2.0))));
                }
                if let Some(f) = filter::field("lens")
                    && let Some((l, _)) = f.choices(conn, 1).ok().and_then(|v| v.into_iter().next())
                {
                    conds.push(Cond::one_of("lens", vec![l]));
                }
                conds.push(Cond::range("iso", None, Some(6400.0)));
                self.query.conds = conds;
                self.filter_bar = true;
                self.open(crate::db::Source::All);
                next(step, at);
            }
            1 if t > Duration::from_secs(6) => {
                shot("1-filterleiste");
                next(step, at);
            }
            2 if t > Duration::from_secs(1) => {
                if let Some(f) = filter::field("shutter") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            3 if t > Duration::from_secs(2) => {
                shot("2-bereich");
                next(step, at);
            }
            4 if t > Duration::from_secs(1) => {
                let idx = self.query.conds.iter().position(|c| c.field == "lens");
                if let Some(f) = filter::field("lens") {
                    self.field_edit = Some(FieldEdit::new(self, f, idx));
                }
                next(step, at);
            }
            5 if t > Duration::from_secs(2) => {
                shot("3-auswahl");
                next(step, at);
            }
            6 if t > Duration::from_secs(1) => {
                if let Some(f) = filter::field("flash") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            7 if t > Duration::from_secs(2) => {
                shot("4-ja-nein");
                next(step, at);
            }
            // Menü „+ Stichwort“: zwei zuletzt verwendete (nur im Speicher), dann öffnen
            8 if t > Duration::from_secs(2) => {
                self.field_edit = None;
                // Testfotos: Stichwörter sofort aus den Sidecars lesen, Beispielfilter weg
                let cancel = std::sync::atomic::AtomicBool::new(false);
                if let Err(e) = fotocore::keywords::index_all(&self.lib, &cancel, |_, _| {}) {
                    log::warn!("Stichwort-Index: {e:#}");
                }
                self.query.conds.clear();
                self.open(crate::db::Source::All);
                self.reload_albums();
                self.settings.recent_keywords = self.filter_keywords.iter().rev().take(2).map(|(k, _)| k.clone()).collect();
                self.picker_open = Some(super::albums::PICKER_KEYWORD.to_string());
                next(step, at);
            }
            9 if t > Duration::from_secs(2) => {
                shot("5-stichwort");
                next(step, at);
            }
            // Tippen filtert, ↓ markiert den zweiten Treffer (Zustand und Aufnahme in
            // getrennten Schritten: das Bildschirmfoto zeigt den laufenden Frame)
            10 if t > Duration::from_secs(1) => {
                self.picker_text = self.filter_keywords.first().and_then(|(k, _)| k.chars().next()).map(String::from).unwrap_or_default();
                self.picker_sel = 1;
                next(step, at);
            }
            11 if t > Duration::from_secs(2) => {
                shot("6-stichwort-tippen");
                next(step, at);
            }
            12 if t > Duration::from_secs(1) => {
                self.picker_open = Some(super::albums::PICKER_PERSON.to_string());
                next(step, at);
            }
            13 if t > Duration::from_secs(2) => {
                shot("7-person");
                next(step, at);
            }
            // Menü „+ Schärfe“, dann der Dialog „Motiv“
            14 if t > Duration::from_secs(1) => {
                self.picker_open = Some(MENU_SHOT.to_string());
                next(step, at);
            }
            15 if t > Duration::from_secs(2) => {
                shot("8-schaerfe-menue");
                next(step, at);
            }
            16 if t > Duration::from_secs(1) => {
                egui::Popup::close_all(ctx);
                if let Some(f) = filter::field("subject") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            17 if t > Duration::from_secs(2) => {
                shot("9-motiv");
                next(step, at);
            }
            // Bereichsdialog „Kopfdrehung“ (Grad, feste Grenzen 0–90)
            18 if t > Duration::from_secs(1) => {
                if let Some(f) = filter::field("head_yaw") {
                    self.field_edit = Some(FieldEdit::new(self, f, None));
                }
                next(step, at);
            }
            19 if t > Duration::from_secs(2) => {
                shot("10-kopfdrehung");
                next(step, at);
            }
            20 if t > Duration::from_secs(2) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }
}

/// Zwei Seiten (ab/bis), je mit Schalter, Regler und Eingabefeld.
fn range_editor(ui: &mut egui::Ui, d: &mut FieldEdit, log: bool) {
    let f = d.field;
    let Some((lo, hi)) = d.bounds else {
        ui.label(RichText::new(tr!("Für dieses Feld liegen noch keine Werte vor.")).color(st::FAINT));
        return;
    };
    ui.label(RichText::new(tr!("Vorhanden: {lo} – {hi}", lo = f.format(lo), hi = f.format(hi))).color(st::MUTED));
    ui.add_space(space::S);
    // logarithmisch nur bei positiven Grenzen sinnvoll
    let log = log && lo > 0.0;
    let (lo, hi) = if hi > lo { (lo, hi) } else { (lo, lo + 1.0) };
    ui.spacing_mut().slider_width = 250.0;
    egui::Grid::new("filter-range").num_columns(3).spacing([space::S, space::S]).show(ui, |ui| {
        for side in 0..2 {
            let (on, v, text, label) = if side == 0 {
                (&mut d.use_min, &mut d.min, &mut d.min_text, tr!("ab"))
            } else {
                (&mut d.use_max, &mut d.max, &mut d.max_text, tr!("bis"))
            };
            ui.checkbox(on, label).on_hover_text(if side == 0 { tr!("Untergrenze verwenden") } else { tr!("Obergrenze verwenden") });
            let slider = egui::Slider::new(v, lo..=hi)
                .logarithmic(log)
                .show_value(false)
                .clamping(egui::SliderClamping::Never);
            let r = ui.add_enabled(*on, slider);
            if r.changed() {
                *v = snap(f, *v);
                *text = f.format(*v);
            }
            let t = ui.add_enabled(*on, fotocore::ui_kit::text_field(text).desired_width(90.0));
            if t.changed()
                && let Some(x) = f.parse(text)
            {
                *v = x;
            }
            if t.lost_focus() {
                *text = f.format(*v);
            }
            ui.end_row();
        }
    });
}

/// Reglerwert auf übliche Stufen runden (Drittelstufen bei Zeit und Blende, ganze Zahlen
/// bei mm/ISO), damit die Anzeige zum Wert passt.
fn snap(f: &Field, v: f64) -> f64 {
    use fotocore::filter::Format;
    match f.kind {
        Kind::Range { format: Format::Shutter, .. } if v > 0.0 => {
            let t = 2f64.powf((v.log2() * 3.0).round() / 3.0);
            // „1/250“ statt 1/251,98: auf den angezeigten Nenner runden
            if t < 0.5 { 1.0 / (1.0 / t).round() } else { (t * 10.0).round() / 10.0 }
        }
        Kind::Range { format: Format::Aperture, .. } if v > 0.0 => (2f64.powf((v.log2() * 6.0).round() / 6.0) * 10.0).round() / 10.0,
        Kind::Range { format: Format::Ev, .. } => (v * 3.0).round() / 3.0,
        Kind::Range { format: Format::Number { decimals, .. }, .. } => {
            let p = 10f64.powi(decimals as i32);
            (v * p).round() / p
        }
        _ => v,
    }
}

/// Liste der vorhandenen Werte zum Ankreuzen (eine davon muss passen), mit Suchfeld.
fn choice_editor(ui: &mut egui::Ui, d: &mut FieldEdit) {
    if d.choices.is_empty() {
        ui.label(RichText::new(tr!("Für dieses Feld liegen noch keine Werte vor.")).color(st::FAINT));
        return;
    }
    ui.label(RichText::new(tr!("Mehrere ankreuzen = Fotos mit einem davon (z. B. zwei Kameras).")).font(st::body(font::SMALL)).color(st::FAINT));
    ui.add(fotocore::ui_kit::text_field(&mut d.search).hint_text(tr!("🔍 Werte durchsuchen …")).desired_width(f32::INFINITY));
    ui.add_space(space::XS);
    let typed = d.search.trim().to_lowercase();
    // Mindesthöhe für die Treffer (bis 300): sonst übernimmt das Fenster die Höhe des zuvor
    // offenen, kleineren Dialogs und schneidet die letzten Werte ab
    // Gesucht wird im gespeicherten (deutschen) und im angezeigten Wert
    let hit = |v: &str| typed.is_empty() || v.to_lowercase().contains(&typed) || filter::choice_text(v).to_lowercase().contains(&typed);
    let rows = d.choices.iter().filter(|(v, _)| hit(v)).count();
    let row_h = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    egui::ScrollArea::vertical().max_height(300.0).min_scrolled_height((rows as f32 * row_h).min(300.0)).auto_shrink([false, true]).show(ui, |ui| {
        for (v, n) in d.choices.iter().filter(|(v, _)| hit(v)) {
            let mut on = d.selected.iter().any(|s| s.eq_ignore_ascii_case(v));
            // Angezeigt übersetzt, gespeichert bleibt der deutsche Wert
            if ui.checkbox(&mut on, format!("{}   ({n})", filter::choice_text(v))).changed() {
                if on {
                    d.selected.push(v.clone());
                } else {
                    d.selected.retain(|s| !s.eq_ignore_ascii_case(v));
                }
            }
        }
    });
    ui.label(RichText::new(tr!("Mehrere angekreuzt: eines davon muss passen.")).font(st::body(font::SMALL)).color(st::FAINT));
}
