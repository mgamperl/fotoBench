//! Abschnitt „KI-Modelle“ im Tab „Pfade und Speicherorte“.
//!
//! Zeigt die Modelle dieser Programmversion (`fotofaces::models::KNOWN`) mit Zweck, Größe und
//! Zustand. „Prüfen“ rechnet die SHA-256-Prüfsummen im Hintergrund, „Neu herunterladen“ lädt
//! einzelne oder alle Modelle neu (Fortschritt, Abbrechen). Ist eine Datei gerade gesperrt,
//! weil ein Hintergrund-Worker das Modell lädt, wartet die neue Fassung als `<name>.new` und
//! wird beim nächsten Start eingesetzt. Nicht mehr benutzte Dateien (frühere Fassungen,
//! abgebrochene Downloads) lassen sich nach Rückfrage in den Papierkorb legen.
//!
//! „Neuere Version“ gibt es nur mit einer neuen Programmversion: URL und Prüfsumme stehen fest
//! im Code, es wird nichts online abgefragt.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, Key, RichText};
use fotocore::i18n::t;
use fotocore::theme::{font, space};
use fotocore::{tr, trn};
use fotocore::ui_kit::Status as Line;
use fotofaces::models::{self, Installed, KNOWN, Leftover, Status};

use crate::style as st;
use crate::ui::App;

#[derive(Default)]
pub(in crate::ui) struct ModelsUi {
    /// Zustand je Modell (Index wie `KNOWN`); `None` = wird gerade geprüft.
    status: Vec<Option<Status>>,
    /// Zuletzt mit Prüfsumme geprüft (sonst nur Größe).
    verified: bool,
    leftovers: Vec<Leftover>,
    check: Option<Check>,
    download: Option<Download>,
    /// Ergebnis des letzten Downloads bzw. Löschens.
    result: Vec<(Line, String)>,
    confirm_delete: bool,
    /// Screenshot-Hook: einmal zum Abschnitt rollen.
    scroll_here: bool,
}

struct Check {
    rx: mpsc::Receiver<(usize, Status)>,
}

struct Download {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Vec<(Line, String)>>,
}

#[derive(Default, Clone)]
struct Progress {
    title: String,
    index: usize,
    count: usize,
    got: u64,
    total: u64,
}

impl ModelsUi {
    pub(in crate::ui) fn busy(&self) -> bool {
        self.check.is_some() || self.download.is_some()
    }

    /// Schnelle Bestandsaufnahme (nur Größen) – beim Öffnen des Tabs und nach Änderungen.
    pub(in crate::ui) fn refresh(&mut self) {
        if self.busy() {
            return;
        }
        self.status = KNOWN.iter().map(|m| Some(models::status(m, false))).collect();
        self.verified = false;
        self.leftovers = models::leftovers();
    }

    /// Prüfsummen aller Modelle im Hintergrund.
    pub(in crate::ui) fn start_check(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.status = vec![None; KNOWN.len()];
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            fotocore::os::background_thread();
            for (i, m) in KNOWN.iter().enumerate() {
                // Fenster zu: aufhören
                if tx.send((i, models::status(m, true))).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        self.check = Some(Check { rx });
    }

    /// Lädt die Modelle `which` (Indizes in `KNOWN`) im Hintergrund neu.
    fn start_download(&mut self, ctx: &egui::Context, which: Vec<usize>) {
        if self.busy() || which.is_empty() {
            return;
        }
        self.result.clear();
        let before: Vec<Option<Status>> = self.status.clone();
        let progress = Arc::new(Mutex::new(Progress { count: which.len(), ..Default::default() }));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        {
            let (progress, cancel, ctx) = (progress.clone(), cancel.clone(), ctx.clone());
            std::thread::spawn(move || {
                fotocore::os::background_thread();
                let mut lines = Vec::new();
                let (mut faces_new, mut faces_same, mut ai_new, mut ai_same) = (false, false, false, false);
                for (n, &i) in which.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        lines.push((Line::Warn, tr!("Abgebrochen – die übrigen Modelle bleiben, wie sie waren.").to_string()));
                        break;
                    }
                    let m = KNOWN[i];
                    {
                        let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                        *p = Progress { title: t(m.title).to_string(), index: n, count: which.len(), got: 0, total: m.size };
                    }
                    let res = models::redownload(
                        m,
                        |_, got, total| {
                            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                            (p.got, p.total) = (got, total);
                            ctx.request_repaint_after(Duration::from_millis(200));
                        },
                        || cancel.load(Ordering::Relaxed),
                    );
                    match res {
                        Ok(how) => {
                            lines.push(match how {
                                Installed::Now => (Line::Ok, tr!("{model}: neu geladen, Prüfsumme stimmt.", model = t(m.title))),
                                Installed::NextStart => (
                                    Line::Warn,
                                    tr!("{model}: neu geladen. Die alte Datei ist gerade in Benutzung und wird beim nächsten Start von fotoLib ersetzt.", model = t(m.title)),
                                ),
                            });
                            // Eine neue Modellkennung (und damit Neurechnen) bringt nur der Ersatz einer veralteten Fassung
                            let was_old = matches!(before.get(i), Some(Some(Status::Outdated)));
                            let ai = models::QUALITY.iter().any(|q| q.name == m.name);
                            if models::TEXT.iter().any(|q| q.name == m.name) {
                                // Textteil: gilt ab dem nächsten Start, nichts neu zu rechnen
                                continue;
                            }
                            match (ai, was_old) {
                                (true, true) => ai_new = true,
                                (true, false) => ai_same = true,
                                (false, true) => faces_new = true,
                                (false, false) => faces_same = true,
                            }
                        }
                        Err(e) if cancel.load(Ordering::Relaxed) => {
                            lines.push((Line::Warn, tr!("{model}: abgebrochen, die bisherige Datei bleibt.", model = t(m.title))));
                            let _ = e;
                        }
                        Err(e) => lines.push((Line::Error, format!("{}: {e:#}", t(m.title)))),
                    }
                }
                if ai_new {
                    lines.push((Line::Warn, tr!("KI-Bewertung: neue Modellfassung – die Hintergrundarbeit rechnet die Fotos damit neu.").into()));
                } else if ai_same {
                    lines.push((
                        Line::Ok,
                        tr!(
                            "KI-Bewertung: gleiche Modellfassung (Kennung {id}) – vorhandene Bewertungen bleiben gültig, nichts muss neu gerechnet werden.",
                            id = fotofaces::quality::MODEL_ID
                        ),
                    ));
                }
                if faces_new {
                    lines.push((Line::Warn, tr!("Gesichter: neue Modellfassung – die Gesichtersuche läuft für die Fotos neu.").into()));
                } else if faces_same {
                    lines.push((
                        Line::Ok,
                        tr!("Gesichter: gleiche Modellfassung (Kennung {id}) – gefundene Gesichter und Personen bleiben gültig.", id = fotofaces::MODEL_ID),
                    ));
                }
                let _ = tx.send(lines);
                ctx.request_repaint();
            });
        }
        self.download = Some(Download { progress, cancel, rx });
    }

    /// Kanäle der Hintergrund-Threads abfragen. Gibt `true` zurück, wenn sich Dateien geändert
    /// haben (dann die Speicheranzeige auffrischen).
    fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        if let Some(c) = &self.check {
            loop {
                match c.rx.try_recv() {
                    Ok((i, s)) => {
                        if let Some(slot) = self.status.get_mut(i) {
                            *slot = Some(s);
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(Duration::from_millis(100));
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let complete = self.status.iter().all(Option::is_some);
                        self.check = None;
                        self.verified = complete;
                        if !complete {
                            self.verified = false;
                            self.refresh();
                        }
                        self.leftovers = models::leftovers();
                        break;
                    }
                }
            }
        }
        if let Some(d) = &self.download {
            match d.rx.try_recv() {
                Ok(lines) => {
                    self.result = lines;
                    self.download = None;
                    self.refresh();
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(200)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = vec![(Line::Error, tr!("Download unerwartet beendet.").into())];
                    self.download = None;
                    self.refresh();
                    changed = true;
                }
            }
        }
        changed
    }
}

fn status_color(s: &Status) -> egui::Color32 {
    match s {
        Status::Present | Status::Verified => st::TEXT,
        Status::Missing | Status::Outdated => st::WARNING,
        Status::Damaged(_) => st::REJECT,
        Status::Pending => st::MUTED,
    }
}

impl App {
    /// Abschnitt „KI-Modelle“ (im Tab „Pfade und Speicherorte“).
    pub(in crate::ui) fn ui_settings_models(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.settings_win.models.status.is_empty() {
            self.settings_win.models.refresh();
        }
        if self.settings_win.models.poll(&ctx) {
            self.settings_win.usage_shown = false;
        }
        let mu = &mut self.settings_win.models;
        ui.add_space(space::L);
        let head = ui.label(RichText::new(tr!("KI-Modelle")).font(st::semibold(font::BODY)).color(st::ACCENT));
        if std::mem::take(&mut mu.scroll_here) {
            head.scroll_to_me(Some(egui::Align::Min));
        }
        ui.add_space(space::XS);
        ui.label(
            RichText::new(
                tr!("Modelle für Gesichtserkennung und KI-Bewertung. Welche Fassung gilt, legt die Programmversion fest (Adresse und Prüfsumme sind fest hinterlegt) – eine neuere Fassung kommt mit einem Programm-Update. „Neu herunterladen“ ersetzt eine beschädigte oder veraltete Datei."),
            )
            .color(st::MUTED)
            .size(font::SMALL),
        );
        ui.add_space(space::S);
        let busy = mu.busy();
        let mut download: Vec<usize> = Vec::new();
        egui::Grid::new(ui.scope_id().with("ki-modelle")).num_columns(5).striped(true).spacing([space::M, space::S]).show(ui, |ui| {
            for h in [tr!("Modell"), tr!("Zweck"), tr!("Dateigröße"), tr!("Zustand"), ""] {
                ui.label(RichText::new(h).color(st::MUTED));
            }
            ui.end_row();
            for (i, m) in KNOWN.iter().enumerate() {
                ui.label(RichText::new(t(m.title)).strong()).on_hover_text(format!("{}\n{}\nSHA-256 {}", m.name, m.url, m.sha256));
                ui.label(t(m.purpose));
                ui.label(fotocore::size_text(m.size));
                match mu.status.get(i).cloned().flatten() {
                    Some(s) => {
                        let tip = match &s {
                            Status::Present => tr!("Größe stimmt; „Prüfen“ rechnet zusätzlich die Prüfsumme nach"),
                            Status::Verified => tr!("Datei vollständig und unverändert"),
                            Status::Missing => tr!("Wird beim ersten Gebrauch automatisch geladen – oder jetzt mit „Herunterladen“"),
                            Status::Damaged(_) => tr!("Die Datei weicht von der erwarteten ab – bitte neu herunterladen"),
                            Status::Outdated => tr!("Datei einer früheren Programmversion – bitte neu herunterladen"),
                            Status::Pending => tr!("Die alte Datei war beim Herunterladen in Benutzung; die neue wird beim nächsten Start von fotoLib eingesetzt"),
                        };
                        ui.label(RichText::new(s.text()).color(status_color(&s))).on_hover_text(tip);
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr!("wird geprüft …"));
                        });
                    }
                }
                let label = if matches!(mu.status.get(i), Some(Some(Status::Missing))) { tr!("Herunterladen") } else { tr!("Neu herunterladen") };
                if ui
                    .add_enabled(!busy, egui::Button::new(label))
                    .on_hover_text(tr!("{name} ({size}) aus dem Internet laden, Prüfsumme prüfen und die vorhandene Datei ersetzen", name = m.name, size = fotocore::size_text(m.size)))
                    .clicked()
                {
                    download.push(i);
                }
                ui.end_row();
            }
        });
        ui.add_space(space::S);
        let needs: Vec<usize> = mu.status.iter().enumerate().filter(|(_, s)| s.as_ref().is_some_and(Status::needs_download)).map(|(i, _)| i).collect();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new(tr!("Prüfen")))
                .on_hover_text(tr!("Prüfsummen (SHA-256) aller Modelle nachrechnen – erkennt beschädigte und veraltete Dateien. Dauert einige Sekunden."))
                .clicked()
            {
                mu.start_check(&ctx);
            }
            if ui
                .add_enabled(!busy && !needs.is_empty(), egui::Button::new(tr!("Fehlende und beschädigte laden")))
                .on_hover_text(tr!("Lädt alle Modelle, die fehlen, beschädigt oder veraltet sind"))
                .clicked()
            {
                download = needs.clone();
            }
            let all: u64 = KNOWN.iter().map(|m| m.size).sum();
            if ui.add_enabled(!busy, egui::Button::new(tr!("Alle neu herunterladen"))).on_hover_text(tr!("Lädt alle Modelle neu ({size})", size = fotocore::size_text(all))).clicked() {
                download = (0..KNOWN.len()).collect();
            }
            if mu.verified && mu.check.is_none() {
                ui.label(RichText::new(tr!("✔ geprüft")).color(st::MUTED));
            }
        });
        if let Some(d) = &mu.download {
            let p = d.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
            ui.add_space(space::S);
            let f = if p.total > 0 { p.got as f32 / p.total as f32 } else { 0.0 };
            let text = if p.count > 1 {
                tr!(
                    "{model} ({n} von {count}): {got} von {total}",
                    model = p.title,
                    n = p.index + 1,
                    count = p.count,
                    got = fotocore::size_text(p.got),
                    total = fotocore::size_text(p.total)
                )
            } else {
                tr!("{model}: {got} von {total}", model = p.title, got = fotocore::size_text(p.got), total = fotocore::size_text(p.total))
            };
            ui.add(egui::ProgressBar::new(f).text(text));
            if ui.add_enabled(!d.cancel.load(Ordering::Relaxed), egui::Button::new(tr!("Abbrechen"))).on_hover_text(tr!("Die vorhandenen Modelldateien bleiben unverändert")).clicked() {
                d.cancel.store(true, Ordering::Relaxed);
            }
        }
        if !mu.result.is_empty() {
            ui.add_space(space::S);
            fotocore::ui_kit::log_lines(ui, "modelle-ergebnis", &mu.result, 140.0);
        }
        if !mu.leftovers.is_empty() {
            ui.add_space(space::S);
            let total: u64 = mu.leftovers.iter().map(|l| l.size).sum();
            ui.label(RichText::new(tr!("Nicht mehr benutzte Dateien im Modellordner: {n} ({size})", n = mu.leftovers.len(), size = fotocore::size_text(total))).color(st::WARNING));
            for l in &mu.leftovers {
                let name = l.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.label(RichText::new(format!("{name} – {}, {}", fotocore::size_text(l.size), l.reason)).color(st::MUTED).size(font::SMALL));
            }
            if ui.add_enabled(!busy, egui::Button::new(tr!("In den Papierkorb …"))).on_hover_text(tr!("Nach Rückfrage in den Papierkorb legen")).clicked() {
                mu.confirm_delete = true;
            }
        }
        if !download.is_empty() {
            mu.start_download(&ctx, download);
        }
    }

    /// Rückfrage zum Löschen übrig gebliebener Modelldateien.
    pub(in crate::ui) fn ui_models_confirm(&mut self, ctx: &egui::Context) {
        let mu = &mut self.settings_win.models;
        if !mu.confirm_delete {
            return;
        }
        let mut close = false;
        let mut delete = false;
        fotocore::ui_kit::dialog(ctx, "modelle-loeschen", 560.0, false, |ui| {
            ui.label(RichText::new(tr!("Alte Modelldateien löschen")).font(st::semibold(font::TITLE)));
            ui.add_space(space::S);
            let total: u64 = mu.leftovers.iter().map(|l| l.size).sum();
            ui.label(trn!(
                mu.leftovers.len(),
                "{n} Datei ({size}) im Modellordner wird nicht mehr gebraucht und kommt in den Papierkorb:",
                "{n} Dateien ({size}) im Modellordner werden nicht mehr gebraucht und kommen in den Papierkorb:",
                size = fotocore::size_text(total)
            ));
            ui.add_space(space::XS);
            for l in &mu.leftovers {
                ui.label(RichText::new(l.path.display().to_string()).monospace().size(font::SMALL));
            }
            ui.add_space(space::S);
            ui.label(RichText::new(tr!("Andere Dateien im Ordner bleiben unangetastet. Die benutzten Modelle werden nicht gelöscht.")).color(st::MUTED));
            ui.add_space(space::M);
            ui.horizontal(|ui| {
                if ui.button(RichText::new(tr!("In den Papierkorb")).strong()).clicked() {
                    delete = true;
                }
                if ui.button(tr!("Abbrechen")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    close = true;
                }
            });
        });
        if delete {
            let paths: Vec<_> = mu.leftovers.iter().map(|l| l.path.clone()).collect();
            mu.result = match models::remove_leftovers(&paths) {
                Ok(n) => vec![(Line::Ok, tr!("{n} alte Modelldateien in den Papierkorb gelegt.", n))],
                Err(e) => vec![(Line::Error, tr!("Löschen fehlgeschlagen: {e}", e = format!("{e:#}")))],
            };
            mu.refresh();
            self.settings_win.usage_shown = false;
            close = true;
        }
        if close {
            self.settings_win.models.confirm_delete = false;
        }
    }

    /// Screenshot-Hook: Prüfsummen prüfen lassen.
    pub(in crate::ui) fn settings_models_check(&mut self, ctx: &egui::Context) {
        self.settings_win.models.start_check(ctx);
    }

    /// Screenshot-Hook: Ist die Prüfung fertig?
    pub(in crate::ui) fn settings_models_idle(&self) -> bool {
        !self.settings_win.models.busy()
    }

    /// Screenshot-Hook: Rückfrage zum Löschen zeigen (nur, wenn es etwas zu löschen gibt).
    pub(in crate::ui) fn settings_models_ask_delete(&mut self) -> bool {
        let mu = &mut self.settings_win.models;
        mu.leftovers = models::leftovers();
        mu.confirm_delete = !mu.leftovers.is_empty();
        mu.confirm_delete
    }

    /// Screenshot-Hook: zum Abschnitt „KI-Modelle“ rollen.
    pub(in crate::ui) fn settings_models_scroll(&mut self) {
        self.settings_win.models.scroll_here = true;
    }

    pub(in crate::ui) fn settings_models_close_dialog(&mut self) {
        self.settings_win.models.confirm_delete = false;
    }
}
