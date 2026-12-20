//! Hilfefenster (gemeinsam mit fotoSync und fotoViewer, `fotocore::help_window`): Tastenkürzel
//! von fotoLib, Handbuch, Versionen. Die Begrüßung beim ersten Start ist Teil der Einführung
//! (`intro.rs`); das Hilfefenster bietet sie erneut an.

use eframe::egui;
use fotocore::help_window::Tab;
use fotocore::tr;

use super::App;

impl App {
    pub(super) fn ui_help(&mut self, ctx: &egui::Context) {
        let groups: [(&str, &[(&[&str], &str)]); 5] = [
            (
                tr!("Bewerten"),
                &[
                    (&["0", "–", "5"], tr!("Sterne setzen (0 = keine)")),
                    (&["P", "Z"], tr!("Pick an/aus")),
                    (&["X"], tr!("Reject an/aus")),
                    (&["U"], tr!("Flag entfernen")),
                    (&["D"], tr!("„zu löschen“ an/aus (toDelete)")),
                    (&["6", "–", "9"], tr!("Farbe Rot/Gelb/Grün/Blau an/aus")),
                    (&[tr!("Rechtsklick")], tr!("Stichwörter: vergeben, umbenennen, entfernen (auch Info-Spalte)")),
                    (&["A"], tr!("Auto-Weiter an/aus (nach P/X/D; Sterne siehe ⚙)")),
                    (&[tr!("Rechtsklick")], tr!("Menü mit Bewertung und Befehlen")),
                ],
            ),
            (
                tr!("Vergleich"),
                &[
                    (&["C"], tr!("Vergleich an/aus (zurück in die vorige Ansicht)")),
                    (&["⇧", "C"], tr!("Serie des Fotos vergleichen (bestes zuerst)")),
                    (&["←", "→"], tr!("aktives Bild wählen")),
                    (&["↑", "↓"], tr!("aktives Bild eine Reihe höher / tiefer")),
                    (&["⇧", "↑", "↓"], tr!("aktives Bild gegen voriges / nächstes tauschen (auch Strg)")),
                    (&[tr!("Strg oder ⇧"), "→", "←"], tr!("Bild dazunehmen / letztes weg (2–9)")),
                    (&[tr!("Leertaste")], tr!("alle auf die Bildmitte zoomen ↔ Einpassen")),
                    (&[tr!("Strg"), tr!("Leertaste")], tr!("jedes auf seinen Fokuspunkt zoomen")),
                    (&["L"], tr!("Zoom/Schwenken synchron an/aus")),
                    (&[tr!("Strg")], tr!("+ Doppelklick/Ziehen/Rad: nur dieses Bild")),
                ],
            ),
            (
                tr!("Navigation"),
                &[
                    (&["←", "→"], tr!("vorheriges / nächstes Bild")),
                    (&["↑", "↓"], tr!("Galerie: Zeile hoch / runter")),
                    (&[tr!("Pos1"), tr!("Ende")], tr!("erstes / letztes Bild")),
                    (&[tr!("Bild↑"), tr!("Bild↓")], tr!("seitenweise · Einzelbild: zoomen")),
                    (&["⇧", "←", "↑", "→", "↓"], tr!("Galerie, Einzelbild: alles bis dorthin markieren")),
                    (&[tr!("Strg"), "←", "↑", "→", "↓"], tr!("Galerie: das Bild dort zusätzlich markieren")),
                    (&[tr!("Strg"), "⇧"], tr!("+ Klick: Mehrfachauswahl")),
                    (&[tr!("Strg"), "A"], tr!("alles auswählen")),
                ],
            ),
            (
                tr!("Ansicht"),
                &[
                    (&["Enter"], tr!("Galerie ↔ Einzelbild")),
                    (&["G", "Esc"], tr!("zurück zur Galerie")),
                    (&[tr!("Leertaste")], tr!("Zoom auf den Fokuspunkt ↔ Einpassen")),
                    (&[tr!("Doppelklick"), tr!("Rad")], tr!("zoomen · Ziehen schwenkt (gezoomt)")),
                    (&[tr!("Rahmen ziehen")], tr!("auf den Ausschnitt zoomen (eingepasst)")),
                    (&[tr!("Klick am Rand")], tr!("Einzelbild: vorheriges / nächstes Bild")),
                    (&["F"], tr!("Fokusquadrat ein/aus")),
                    (&["N"], tr!("Personen (Gesichter) im Einzelbild ein/aus")),
                    (&["I"], tr!("Info: Aufnahmedaten (Brennweite, Belichtung …) ein/aus")),
                    (&["B"], tr!("Filmstreifen (vorige / nächste Bilder) ein/aus")),
                    (&["R"], tr!("JPG ↔ RAF (eingebettetes JPEG)")),
                    (&["K"], tr!("Einzelbild: zuschneiden, Horizont ausrichten, drehen, spiegeln")),
                    (&[tr!("Strg"), "Z"], tr!("letzte Änderung rückgängig (Reiter „Aktivität“)")),
                    (&["+", "−"], tr!("Miniaturen größer / kleiner")),
                    (&["?", "F1"], tr!("diese Hilfe")),
                ],
            ),
            (
                tr!("Ordner umsortieren (Konflikte)"),
                &[
                    (&["1", "–", "4"], tr!("Vorhandene / Neue / Beide behalten / Überspringen")),
                    (&["B"], tr!("beste Auflösung wählen")),
                    (&["⇧", "↑", "↓"], tr!("Bereich markieren (auch ⇧+Klick)")),
                    (&[tr!("Strg"), "↑", "↓"], tr!("nächste Zeile dazu markieren (auch Strg+Klick)")),
                    (&[tr!("Strg"), "A"], tr!("alle Konflikte markieren")),
                    (&["Esc"], tr!("Markierung aufheben")),
                ],
            ),
        ];
        let footer = [
            tr!("Bewertungen stehen in <Name>.xmp neben den Fotos – lesbar für Lightroom, digiKam, DxO und LightCraft."),
            tr!("digiKam: Sidecars „kompatibel mit kommerziellen Programmen“.  Lightroom / LightCraft: „Metadaten aus Datei(en) lesen“."),
        ];
        self.help_shots(ctx);
        self.help.intro_button = true;
        self.help.show(ctx, &groups, &footer);
        if std::mem::take(&mut self.help.intro_clicked) {
            self.show_intro();
        }
    }

    /// Hilfefenster auf einem Reiter öffnen bzw. schließen, wenn es diesen schon zeigt.
    pub(super) fn toggle_help(&mut self, tab: Tab) {
        if self.help.open && self.help.tab == tab {
            self.help.open = false;
        } else {
            self.help.open_tab(tab);
        }
    }

    /// Screenshot-Hook `FOTORATING_HELP_SHOTS=<ordner>`: öffnet das Hilfefenster nacheinander auf
    /// den Reitern Tastenkürzel, Handbuch (Kapitel „Bildqualität“) und Versionen, speichert je ein
    /// PNG (`help-1-tasten.png` …) und beendet fotoLib.
    pub(super) fn help_shots(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STEP: AtomicU32 = AtomicU32::new(0);
        static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let Some(dir) = std::env::var_os("FOTORATING_HELP_SHOTS").map(std::path::PathBuf::from) else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let t = at.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
        let step = STEP.load(Ordering::SeqCst);
        let shot = |name: &str| {
            let path = dir.join(name);
            ctx.request_screenshot(move |img| {
                let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let _ = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, raw).map(|i| i.save(&path));
            });
        };
        let tabs = [(Tab::Shortcuts, "help-1-tasten.png"), (Tab::Manual, "help-2-handbuch.png"), (Tab::Versions, "help-3-versionen.png")];
        // gerade Schritte: Reiter wählen, ungerade: aufnehmen (erst im nächsten Bild sichtbar)
        match step {
            0 | 2 | 4 if t > 1.5 => {
                self.intro = None;
                self.help.open_tab(tabs[step as usize / 2].0);
                *at = Some(std::time::Instant::now());
                STEP.store(step + 1, Ordering::SeqCst);
            }
            1 | 3 | 5 if t > 2.0 => {
                shot(tabs[step as usize / 2].1);
                *at = Some(std::time::Instant::now());
                STEP.store(step + 1, Ordering::SeqCst);
            }
            6 if t > 1.5 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    /// Handbuch im Hilfefenster öffnen.
    pub(super) fn open_manual(&mut self) {
        self.help.open_tab(Tab::Manual);
    }
}
