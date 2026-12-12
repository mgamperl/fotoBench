//! Gesichtsausschnitte als Texturen: aus dem Cache laden bzw. im Hintergrund erzeugen
//! (für aus XMP eingelesene Gesichter gibt es noch keinen Ausschnitt). Dazu die Miniatur
//! des ganzen Fotos (Vorschau-Cache) für die Übersicht beim Zuordnen.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use fotocore::faces::{Face, FaceBox};

/// Höchstzahl gleichzeitig gehaltener Texturen.
const MAX_TEX: usize = 1500;

struct Queue {
    /// zuletzt angeforderte zuerst
    /// (Schlüssel, Datei, Rahmen – ohne Rahmen: ganzes Foto)
    jobs: Vec<(String, PathBuf, Option<FaceBox>)>,
    queued: HashSet<String>,
}

pub struct Thumbs {
    tex: HashMap<String, (TextureHandle, u64)>,
    failed: HashSet<String>,
    requested: HashSet<String>,
    shared: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<(String, Option<ColorImage>)>,
    frame: u64,
}

impl Thumbs {
    pub fn new(ctx: egui::Context) -> Thumbs {
        let shared = Arc::new((Mutex::new(Queue { jobs: Vec::new(), queued: HashSet::new() }), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        for i in 0..2 {
            let shared = shared.clone();
            let tx = tx.clone();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name(format!("face-thumbs-{i}"))
                .spawn(move || {
                    loop {
                        let (key, path, bx) = {
                            let (m, cv) = &*shared;
                            let mut q = m.lock().unwrap();
                            while q.jobs.is_empty() {
                                q = cv.wait(q).unwrap();
                            }
                            let j = q.jobs.pop().unwrap();
                            q.queued.remove(&j.0);
                            j
                        };
                        let img = match bx {
                            Some(bx) => fotofaces::scan::crop_image(&path, &bx),
                            None => photo_thumb(&path),
                        };
                        let img = img
                            .map(|i| i.to_rgb8())
                            .map(|rgb| ColorImage::from_rgb([rgb.width() as usize, rgb.height() as usize], rgb.as_raw()))
                            .map_err(|e| log::warn!("Gesichtsausschnitt {}: {e:#}", path.display()))
                            .ok();
                        if tx.send((key, img)).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                })
                .expect("Thumb-Thread");
        }
        Thumbs { tex: HashMap::new(), failed: HashSet::new(), requested: HashSet::new(), shared, rx, frame: 0 }
    }

    /// Fertige Ausschnitte übernehmen; einmal pro Frame aufrufen.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        while let Ok((key, img)) = self.rx.try_recv() {
            self.requested.remove(&key);
            match img {
                Some(img) => {
                    let t = ctx.load_texture(format!("face:{key}"), img, TextureOptions::LINEAR);
                    self.tex.insert(key, (t, self.frame));
                }
                None => {
                    self.failed.insert(key);
                }
            }
        }
        if self.tex.len() > MAX_TEX {
            let mut v: Vec<(String, u64)> = self.tex.iter().map(|(k, (_, f))| (k.clone(), *f)).collect();
            v.sort_by_key(|(_, f)| *f);
            for (k, _) in v.into_iter().take(self.tex.len() - MAX_TEX * 3 / 4) {
                self.tex.remove(&k);
            }
        }
    }

    pub fn get(&mut self, f: &Face) -> Option<TextureHandle> {
        let key = fotocore::faces::crop_path(&f.path, &f.bx).to_string_lossy().to_string();
        if let Some((t, used)) = self.tex.get_mut(&key) {
            *used = self.frame;
            return Some(t.clone());
        }
        if self.failed.contains(&key) || self.requested.contains(&key) {
            // bereits angefordert: nach vorn holen (zuletzt sichtbar zuerst)
            return None;
        }
        self.requested.insert(key.clone());
        let (m, cv) = &*self.shared;
        let mut q = m.lock().unwrap();
        if q.queued.insert(key.clone()) {
            q.jobs.push((key, f.path.clone(), Some(f.bx)));
            cv.notify_one();
        }
        None
    }

    /// Miniatur des ganzen Fotos (gedreht wie die Gesichtsrahmen) oder `None`, solange sie lädt.
    pub fn photo(&mut self, path: &Path) -> Option<TextureHandle> {
        let key = format!("photo:{}", path.to_string_lossy().to_lowercase());
        if let Some((t, used)) = self.tex.get_mut(&key) {
            *used = self.frame;
            return Some(t.clone());
        }
        if self.failed.contains(&key) || self.requested.contains(&key) {
            return None;
        }
        self.requested.insert(key.clone());
        let (m, cv) = &*self.shared;
        let mut q = m.lock().unwrap();
        if q.queued.insert(key.clone()) {
            q.jobs.push((key, path.to_path_buf(), None));
            cv.notify_one();
        }
        None
    }

    /// Ausschnitte neu laden (z. B. nach einem Scan).
    pub fn forget_failed(&mut self) {
        self.failed.clear();
    }
}

/// Miniatur aus dem Vorschau-Cache, bei Bedarf erzeugt.
fn photo_thumb(path: &Path) -> anyhow::Result<image::DynamicImage> {
    let (thumb, _) = fotocore::preview::preview_paths(path);
    if !thumb.is_file() {
        fotocore::preview::generate_thumb(path)?;
    }
    Ok(image::open(&thumb)?)
}
