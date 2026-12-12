//! Schreibt Gesichter/Personen in die XMP-Sidecars und berechnet Vorschläge neu – im
//! Hintergrund, damit die Oberfläche flüssig bleibt.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui;
use fotocore::faces::SuggestParams;
use fotocore::library::Library;

/// Datenbank-Änderung, die im Hintergrund läuft; liefert die neu zu schreibenden Aufnahmen.
pub type DbOp = Box<dyn FnOnce(&Library) -> anyhow::Result<Vec<(PathBuf, String)>> + Send>;

pub enum Job {
    /// Gesichter/Personen in der Library ändern (z. B. Vorschläge übernehmen), danach die
    /// betroffenen Sidecars schreiben. `what` erscheint bei Fehlern in der Statuszeile.
    Apply { what: String, op: DbOp },
    /// Aufnahmen (Ordner, Stamm) neu schreiben; `remove` = zusätzlich zu entfernende Stichwörter
    Write { groups: Vec<(PathBuf, String)>, remove: Vec<String> },
    /// Vorschläge neu berechnen
    Refresh,
    /// Unbekannte Gesichter nach Ähnlichkeit sortiert laden (nach einem Refresh im selben Bündel)
    Unknown,
}

pub enum Done {
    /// Änderungen aus [`Job::Apply`] gespeichert (Fehlermeldungen, falls welche)
    Applied { errors: Vec<String> },
    Written { count: usize, errors: Vec<String> },
    Refreshed,
    Unknown(Vec<fotocore::faces::Face>),
}

pub struct Worker {
    tx: Sender<Job>,
    pub rx: Receiver<Done>,
    /// Aufträge in Arbeit (für die Anzeige)
    pub pending: usize,
}

impl Worker {
    pub fn new(ctx: egui::Context) -> Worker {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (done, rx) = mpsc::channel();
        // Schärfe älterer Gesichter einmalig nachmessen (aus den Ausschnitten im Cache), damit
        // ganz unscharfe kleine Gesichter keine Vorschläge mehr bekommen; danach neu berechnen
        let refresh = tx.clone();
        let _ = std::thread::Builder::new().name("faces-sharpness".into()).spawn(move || {
            let lib = match Library::open_default() {
                Ok(l) => l,
                Err(e) => return log::warn!("Schärfe nachmessen: {e:#}"),
            };
            let (start, mut total) = (std::time::Instant::now(), 0);
            loop {
                match fotocore::faces::backfill_sharpness(&lib, 500) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(e) => {
                        log::warn!("Schärfe nachmessen: {e:#}");
                        break;
                    }
                }
            }
            if total > 0 {
                log::info!("Gesichtsschärfe nachgemessen: {total} in {:.1} s", start.elapsed().as_secs_f32());
                let _ = refresh.send(Job::Refresh);
            }
        });
        std::thread::Builder::new()
            .name("faces-writer".into())
            .spawn(move || {
                let lib = match Library::open_default() {
                    Ok(l) => l,
                    Err(e) => {
                        log::error!("Library: {e:#}");
                        return;
                    }
                };
                while let Ok(first) = jobs.recv() {
                    // Aufträge bündeln: Aufnahmen nur einmal schreiben, einmal neu berechnen
                    let mut batch = vec![first];
                    while let Ok(j) = jobs.try_recv() {
                        batch.push(j);
                    }
                    let mut groups: Vec<(PathBuf, String)> = Vec::new();
                    let mut remove: Vec<String> = Vec::new();
                    let mut refresh = false;
                    let mut unknown = false;
                    let mut writes = 0;
                    let mut applied: Option<Vec<String>> = None;
                    for j in batch {
                        match j {
                            Job::Apply { what, op } => {
                                writes += 1;
                                let errs = applied.get_or_insert_with(Vec::new);
                                match op(&lib) {
                                    Ok(g) => {
                                        for x in g {
                                            if !groups.iter().any(|(f, s)| f == &x.0 && s.eq_ignore_ascii_case(&x.1)) {
                                                groups.push(x);
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::error!("{what}: {e:#}");
                                        errs.push(format!("{}: {e:#}", fotocore::i18n::t(&what)));
                                    }
                                }
                            }
                            Job::Write { groups: g, remove: r } => {
                                writes += 1;
                                for x in g {
                                    if !groups.iter().any(|(f, s)| f == &x.0 && s.eq_ignore_ascii_case(&x.1)) {
                                        groups.push(x);
                                    }
                                }
                                remove.extend(r);
                            }
                            Job::Refresh => refresh = true,
                            Job::Unknown => unknown = true,
                        }
                    }
                    if let Some(errors) = applied {
                        let _ = done.send(Done::Applied { errors });
                        ctx.request_repaint();
                    }
                    if writes > 0 {
                        let mut errors = Vec::new();
                        for (folder, stem) in &groups {
                            if let Err(e) = fotocore::xmp_faces::write_group(&lib, folder, stem, &remove) {
                                log::error!("{}: {e:#}", folder.join(stem).display());
                                errors.push(format!("{stem}: {e:#}"));
                            }
                        }
                        let _ = done.send(Done::Written { count: groups.len(), errors });
                        for _ in 1..writes {
                            let _ = done.send(Done::Written { count: 0, errors: Vec::new() });
                        }
                    }
                    if refresh {
                        match fotocore::faces::refresh_suggestions(&lib, &SuggestParams::default()) {
                            Ok(_) => {
                                let _ = done.send(Done::Refreshed);
                            }
                            Err(e) => log::error!("Vorschläge: {e:#}"),
                        }
                    }
                    if unknown {
                        match fotocore::faces::unknown_faces(&lib) {
                            Ok(v) => {
                                let _ = done.send(Done::Unknown(v));
                            }
                            Err(e) => {
                                log::error!("Unbekannte Gesichter: {e:#}");
                                let _ = done.send(Done::Unknown(Vec::new()));
                            }
                        }
                    }
                    ctx.request_repaint();
                }
            })
            .expect("Writer-Thread");
        Worker { tx, rx, pending: 0 }
    }

    pub fn send(&mut self, j: Job) {
        if matches!(j, Job::Write { .. } | Job::Apply { .. }) {
            self.pending += 1;
        }
        let _ = self.tx.send(j);
    }
}
