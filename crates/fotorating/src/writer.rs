//! Schreibt Bewertungen im Hintergrund in die XMP-Sidecars (und optional in JPGs).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use fotocore::xmp::{Extra, Labels};

pub struct Request {
    pub folder: PathBuf,
    pub stem: String,
    pub exts: Vec<String>,
    pub jpegs: Vec<PathBuf>,
    pub labels: Labels,
    /// Farbe bzw. Stichwort (z. B. `nsfw`) mitändern
    pub extra: Extra,
    pub embed_jpeg: bool,
}

pub struct Outcome {
    pub stem: String,
    pub error: Option<String>,
}

pub struct Writer {
    tx: Sender<Request>,
    pub rx: Receiver<Outcome>,
    /// Noch nicht geschriebene Aufträge (siehe [`Writer::pending`])
    pending: Arc<AtomicUsize>,
}

impl Writer {
    pub fn new(ctx: eframe::egui::Context) -> Writer {
        let (tx, jobs) = mpsc::channel::<Request>();
        let (done, rx) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let left = pending.clone();
        std::thread::Builder::new()
            .name("xmp-writer".into())
            .spawn(move || {
                let lib = fotocore::library::Library::open_default().map_err(|e| log::error!("Library: {e:#}")).ok();
                while let Ok(first) = jobs.recv() {
                    // Mehrfache Änderungen derselben Aufnahme zusammenfassen (nur die letzte zählt)
                    let mut batch = vec![first];
                    let mut taken = 1;
                    while let Ok(mut r) = jobs.try_recv() {
                        taken += 1;
                        // Ältere Farb-/Stichwortänderungen derselben Aufnahme gehen nicht verloren
                        if let Some(i) = batch.iter().position(|b: &Request| b.folder == r.folder && b.stem.eq_ignore_ascii_case(&r.stem)) {
                            let old = batch.remove(i);
                            if r.extra.color.is_none() {
                                r.extra.color = old.extra.color;
                            }
                            if r.extra.taken.is_none() {
                                r.extra.taken = old.extra.taken;
                            }
                            // Feld-Änderungen ebenso (der letzte Wert je Feld gilt)
                            let mut fields = old.extra.fields;
                            fields.append(&mut r.extra.fields);
                            r.extra.fields = fields;
                            // Stichwort-Änderungen der Reihe nach: erst die älteren
                            let mut kws = old.extra.keywords;
                            kws.append(&mut r.extra.keywords);
                            r.extra.keywords = kws;
                        }
                        batch.push(r);
                    }
                    let merged = taken - batch.len();
                    left.fetch_sub(merged, Ordering::SeqCst);
                    for r in batch {
                        let error = write(&r, lib.as_ref()).err().map(|e| format!("{e:#}"));
                        if let Some(e) = &error {
                            log::error!("{}: {e}", r.stem);
                        }
                        left.fetch_sub(1, Ordering::SeqCst);
                        let _ = done.send(Outcome { stem: r.stem, error });
                        ctx.request_repaint();
                    }
                }
            })
            .expect("Writer-Thread");
        Writer { tx, rx, pending }
    }

    pub fn send(&self, r: Request) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(r).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Zähler der noch nicht geschriebenen Aufträge (0 = alle Sidecars geschrieben), z. B. um
    /// vor dem Löschen zu warten, damit keine Sidecar nach dem Löschen neu entsteht.
    pub fn pending(&self) -> Arc<AtomicUsize> {
        self.pending.clone()
    }
}

fn write(r: &Request, lib: Option<&fotocore::library::Library>) -> anyhow::Result<()> {
    fotocore::rating::write_with(&r.folder, &r.stem, &r.exts, &r.jpegs, &r.labels, &r.extra, r.embed_jpeg, lib)?;
    if r.extra.is_empty() {
        log::info!("{}: {:?}", r.folder.join(&r.stem).display(), r.labels);
    } else {
        log::info!("{}: {:?} {:?}", r.folder.join(&r.stem).display(), r.labels, r.extra);
    }
    Ok(())
}
