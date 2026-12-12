//! Hintergrund-Threads: Ordner einlesen, Bilder und Miniaturen dekodieren.
//!
//! Die Threads starten schon vor dem Fenster, damit das erste Bild parallel zur
//! Fenster-/OpenGL-Initialisierung dekodiert wird.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use eframe::egui::{self, ColorImage};
use fotocore::group::Group;
use image::DynamicImage;

/// Größte Texturkante (OpenGL-Limit üblicher Grafikkarten).
pub const MAX_TEXTURE: u32 = 16384;

pub enum Msg {
    Folder { dir: PathBuf, groups: Vec<Group> },
    /// `full == false`: schnelle Vorschau aus dem Cache, das volle Bild folgt.
    Image { path: PathBuf, image: Arc<ColorImage>, full: bool, orig_size: [usize; 2] },
    ImageError { path: PathBuf, error: String },
    Thumb { path: PathBuf, image: Option<Arc<ColorImage>> },
    VideoInfo { path: PathBuf, info: fotocore::video::VideoInfo },
    Edited { result: Result<(Arc<DynamicImage>, Arc<ColorImage>), String> },
    Saved { result: Result<PathBuf, String>, overwritten: bool },
    Status { text: String, error: bool },
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Job {
    Preview(PathBuf),
    Full(PathBuf),
}

#[derive(Default)]
struct Queue {
    images: VecDeque<Job>,
    image_busy: HashSet<Job>,
    /// Miniaturen: zuletzt angeforderte zuerst (sichtbare Zeilen).
    thumbs: Vec<PathBuf>,
}

pub struct Loader {
    tx: Sender<Msg>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    ctx: Arc<OnceLock<egui::Context>>,
}

impl Clone for Loader {
    fn clone(&self) -> Self {
        Loader { tx: self.tx.clone(), queue: self.queue.clone(), ctx: self.ctx.clone() }
    }
}

impl Loader {
    pub fn start() -> (Loader, Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let loader = Loader { tx, queue: Arc::default(), ctx: Arc::default() };
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        for _ in 0..2 {
            let l = loader.clone();
            std::thread::spawn(move || l.image_worker());
        }
        for _ in 0..(cpus / 2).clamp(1, 4) {
            let l = loader.clone();
            std::thread::spawn(move || l.thumb_worker());
        }
        (loader, rx)
    }

    pub fn set_ctx(&self, ctx: &egui::Context) {
        let _ = self.ctx.set(ctx.clone());
        ctx.request_repaint();
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        if let Some(c) = self.ctx.get() {
            c.request_repaint();
        }
    }

    pub fn scan_folder(&self, dir: PathBuf) {
        let l = self.clone();
        std::thread::spawn(move || {
            let groups = fotocore::group::scan_dir(&dir).unwrap_or_default();
            l.send(Msg::Folder { dir, groups });
        });
    }

    /// Ersetzt die Bild-Warteschlange (Reihenfolge = Priorität).
    pub fn want_images(&self, jobs: Vec<Job>) {
        let (m, cv) = &*self.queue;
        let mut q = m.lock().unwrap();
        q.images = jobs.into_iter().filter(|j| !q.image_busy.contains(j)).collect();
        cv.notify_all();
    }

    pub fn want_thumb(&self, path: PathBuf) {
        let (m, cv) = &*self.queue;
        m.lock().unwrap().thumbs.push(path);
        cv.notify_all();
    }

    /// Dauer/Größe eines Videos im Hintergrund lesen.
    pub fn want_video_info(&self, path: PathBuf) {
        let l = self.clone();
        std::thread::spawn(move || {
            let info = fotocore::video::info(&path);
            l.send(Msg::VideoInfo { path, info });
        });
    }

    pub fn clear_thumbs(&self) {
        self.queue.0.lock().unwrap().thumbs.clear();
    }

    fn image_worker(self) {
        loop {
            let job = {
                let (m, cv) = &*self.queue;
                let mut q = m.lock().unwrap();
                loop {
                    if let Some(j) = q.images.pop_front() {
                        if q.image_busy.insert(j.clone()) {
                            break j;
                        }
                    } else {
                        q = cv.wait(q).unwrap();
                    }
                }
            };
            match &job {
                Job::Preview(path) => {
                    // Vorschau aus dem gemeinsamen Cache, sonst das eingebettete
                    // Vorschaubild großer JPEGs (unscharf, aber sofort da; das Original
                    // dekodiert Job::Full ohnehin), sonst die Bildschirmvorschau jetzt
                    // erzeugen (neuer Ordner, fotoSync im Hintergrund noch nicht so weit)
                    let (_, screen) = fotocore::preview::preview_paths(path);
                    let read = || {
                        std::fs::read(&screen).ok().and_then(|b| fotocore::preview::decode_jpeg(&b).ok()).map(|i| {
                            let s = [i.width() as usize, i.height() as usize];
                            (i, s)
                        })
                    };
                    let big_jpeg = matches!(fotocore::group::kind_of(path), Some(fotocore::group::Kind::Jpeg))
                        && std::fs::metadata(path).map(|m| m.len() > 4_000_000).unwrap_or(false);
                    let img = read().or_else(|| big_jpeg.then(|| crate::decode::embedded_preview(path)).flatten()).or_else(|| {
                        let made = !fotocore::group::is_video(path)
                            && matches!(fotocore::preview::generate_screen(path), Ok(fotocore::preview::Outcome::Created));
                        if made { read() } else { None }
                    });
                    if let Some((img, orig)) = img {
                        self.send(Msg::Image { path: path.clone(), image: Arc::new(to_color_image(&img)), full: false, orig_size: orig });
                    }
                }
                Job::Full(path) => match crate::decode::decode(path) {
                    Ok(img) => {
                        let orig = [img.width() as usize, img.height() as usize];
                        let img = if img.width().max(img.height()) > MAX_TEXTURE { img.thumbnail(MAX_TEXTURE, MAX_TEXTURE) } else { img };
                        self.send(Msg::Image { path: path.clone(), image: Arc::new(to_color_image(&img)), full: true, orig_size: orig });
                    }
                    Err(e) => self.send(Msg::ImageError { path: path.clone(), error: format!("{e:#}") }),
                },
            }
            let mut q = self.queue.0.lock().unwrap();
            q.image_busy.remove(&job);
            q.images.retain(|j| j != &job);
        }
    }

    fn thumb_worker(self) {
        loop {
            let path = {
                let (m, cv) = &*self.queue;
                let mut q = m.lock().unwrap();
                loop {
                    if let Some(p) = q.thumbs.pop() {
                        break p;
                    }
                    q = cv.wait(q).unwrap();
                }
            };
            if fotocore::group::is_video(&path) {
                let info = fotocore::video::info(&path);
                self.send(Msg::VideoInfo { path: path.clone(), info });
            }
            let image = thumbnail(&path).map(|i| Arc::new(to_color_image(&i)));
            self.send(Msg::Thumb { path, image });
        }
    }
}

/// Miniatur aus dem gemeinsamen Vorschau-Cache; fehlt sie, wird sie erzeugt und
/// im Cache abgelegt (Miniatur + Bildschirmvorschau, wie bei fotoSync).
pub fn thumbnail(path: &Path) -> Option<DynamicImage> {
    let (thumb, screen) = fotocore::preview::preview_paths(path);
    let read = |p: &Path| std::fs::read(p).ok().and_then(|b| fotocore::preview::decode_jpeg(&b).ok());
    if let Some(img) = read(&thumb) {
        return Some(img);
    }
    let video = fotocore::group::is_video(path);
    // Nur die Miniatur: die Bildschirmvorschau zieht fotoSync im Hintergrund nach, oder sie
    // entsteht, sobald das Bild geöffnet wird (Job::Preview)
    if !video && let Ok(fotocore::preview::Outcome::Created) = fotocore::preview::generate_thumb(path) {
        if let Some(img) = read(&thumb) {
            return Some(img);
        }
    }
    // andere Formate (PNG, HEIF, RAWs über WIC …), Videos über die Shell
    let img = if video { fotocore::video::thumbnail(path, fotocore::preview::SCREEN_SIZE).ok()? } else { crate::decode::decode(path).ok()? };
    let screen_img = if img.width().max(img.height()) > fotocore::preview::SCREEN_SIZE {
        img.thumbnail(fotocore::preview::SCREEN_SIZE, fotocore::preview::SCREEN_SIZE)
    } else {
        img
    };
    let t = screen_img.thumbnail(fotocore::preview::THUMB_SIZE, fotocore::preview::THUMB_SIZE);
    if fotocore::preview::create_cache_dir(&thumb).is_ok() {
        let _ = write_cache_jpeg(&screen_img, &screen, 88);
        let _ = write_cache_jpeg(&t, &thumb, 82);
    }
    Some(t)
}

fn write_cache_jpeg(img: &DynamicImage, path: &Path, quality: u8) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut w = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, quality);
        img.to_rgb8().write_with_encoder(enc)?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn to_color_image(img: &DynamicImage) -> ColorImage {
    let size = [img.width() as usize, img.height() as usize];
    match img {
        DynamicImage::ImageRgb8(rgb) => ColorImage::from_rgb(size, rgb.as_raw()),
        DynamicImage::ImageRgba8(rgba) => ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        other if !other.color().has_alpha() => ColorImage::from_rgb(size, other.to_rgb8().as_raw()),
        other => ColorImage::from_rgba_unmultiplied(size, other.to_rgba8().as_raw()),
    }
}
