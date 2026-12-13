//! Vorschau-Cache.
//!
//! Für jede Bilddatei werden zwei JPEGs im Cache abgelegt:
//! * `<key>_t.jpg` – Miniatur, lange Kante [`THUMB_SIZE`]
//! * `<key>_s.jpg` – Bildschirmvorschau, lange Kante [`SCREEN_SIZE`]
//!
//! `key` = BLAKE3 des kleingeschriebenen Dateipfads (32 Hex-Zeichen), abgelegt
//! unter `previews\<key[0..2]>\`. Die Vorschauen sind bereits gemäß
//! EXIF-Orientierung gedreht.
//!
//! Quelle: JPEG direkt; Kamera-RAWs (RAF, NEF, CR2/CR3, ARW, ORF, RW2, DNG …) über das größte
//! eingebettete JPEG ([`crate::raw`], bei der X-T5 4416×2944, bei Nikon Z meist volle Auflösung).
//! PNG wird dekodiert (Transparenz auf Weiß). Videos: Standbild der Windows-Shell. HEIF wird (noch) nicht unterstützt -> Zustand `unsupported`.
//! Für die 100-%-Ansicht muss das Original geladen werden.
//!
//! **Ausgeblendete Inhalte** (ausgeblendete Ordner und Aufnahmen ausgeblendeter statischer Alben, siehe
//! [`crate::hidden`]) landen nie im gemeinsamen Cache, sondern in einem versteckten Ordner
//! [`PRIVATE_DIR`] direkt beim Foto (`<Ordner>\.fotosync\previews`, Gesichter unter
//! `…\.fotosync\faces`). So bleiben sie schnell und liegen nur dort, wo die Fotos liegen –
//! ist der Datenträger nicht da oder verschlüsselt, sind es die Vorschauen auch.
//! [`relocate_private`] verschiebt bereits vorhandene Vorschauen dorthin.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use image::{DynamicImage, ImageDecoder};

pub const THUMB_SIZE: u32 = 400;
pub const SCREEN_SIZE: u32 = 2560;

pub fn cache_key(path: &Path) -> String {
    let norm = path.to_string_lossy().to_lowercase();
    blake3::hash(norm.as_bytes()).to_hex()[..32].to_string()
}

/// (Miniatur, Bildschirmvorschau) – für ausgeblendete Aufnahmen im versteckten Ordner beim Foto.
pub fn preview_paths(path: &Path) -> (PathBuf, PathBuf) {
    if is_private(path) {
        return private_preview_paths(path);
    }
    central_preview_paths(path)
}

/// Ort im gemeinsamen Cache (`%LOCALAPPDATA%\fotoSync\previews`).
pub fn central_preview_paths(path: &Path) -> (PathBuf, PathBuf) {
    let key = cache_key(path);
    let dir = crate::paths::preview_dir().join(&key[..2]);
    (dir.join(format!("{key}_t.jpg")), dir.join(format!("{key}_s.jpg")))
}

/// Versteckter Ordner neben ausgeblendeten Fotos für deren Vorschauen und Gesichtsausschnitte.
pub const PRIVATE_DIR: &str = ".fotosync";

/// `<Ordner des Fotos>\.fotosync\<sub>`
pub fn private_dir(path: &Path, sub: &str) -> PathBuf {
    path.parent().unwrap_or(Path::new("")).join(PRIVATE_DIR).join(sub)
}

/// Schlüssel nur aus dem Dateinamen: Der Ordner liegt beim Foto, so bleiben die Vorschauen
/// gültig, wenn der Ordner umbenannt oder verschoben wird.
fn private_preview_paths(path: &Path) -> (PathBuf, PathBuf) {
    let key = cache_key(Path::new(path.file_name().unwrap_or_default()));
    let dir = private_dir(path, "previews");
    (dir.join(format!("{key}_t.jpg")), dir.join(format!("{key}_s.jpg")))
}

/// Legt den Ordner für eine Cache-Datei an; liegt er in [`PRIVATE_DIR`], wird dieser versteckt.
pub fn create_cache_dir(file: &Path) -> std::io::Result<()> {
    let Some(dir) = file.parent() else { return Ok(()) };
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    if let Some(p) = dir.ancestors().find(|a| a.file_name().is_some_and(|n| n == PRIVATE_DIR)) {
        crate::os::set_hidden(p);
    }
    Ok(())
}

/// Verschiebt vorhandene Vorschauen nach einer Umbenennung der Originaldatei.
pub fn move_cached(old: &Path, new: &Path) {
    let (ot, os) = preview_paths(old);
    let (nt, ns) = preview_paths(new);
    for (a, b) in [(ot, nt), (os, ns)] {
        if a.exists() {
            let _ = create_cache_dir(&b);
            let _ = std::fs::rename(&a, &b);
        }
    }
}

/// Liefert die JPEG-Bytes einer Datei: die Datei selbst oder bei Kamera-RAWs das größte
/// eingebettete JPEG (mit der Ausrichtung der RAW-Datei, siehe [`crate::raw::read_preview`]).
pub fn source_jpeg(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut f = std::fs::File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    let mut head = [0u8; 16];
    let n = f.read(&mut head)?;
    if n >= 3 && head[..3] == [0xFF, 0xD8, 0xFF] {
        f.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        return Ok(Some(buf));
    }
    // Nur echte RAWs: ein gewöhnliches TIFF hätte höchstens eine winzige Miniatur
    if crate::raw::is_raw_container(&head[..n]) && crate::group::kind_of(path) == Some(crate::group::Kind::Raw) {
        let jpeg = crate::raw::read_preview(path)?;
        if jpeg.is_none() && head.starts_with(b"FUJIFILMCCD-RAW") {
            bail!("RAF ohne gültiges eingebettetes JPEG");
        }
        return Ok(jpeg);
    }
    Ok(None)
}

/// Dekodiert JPEG-Bytes und wendet die EXIF-Orientierung an.
pub fn decode_jpeg(bytes: &[u8]) -> Result<DynamicImage> {
    let mut dec = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))?;
    let orientation = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec)?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// Ist die Datei ein PNG (nach Dateikopf)?
pub fn is_png(path: &Path) -> bool {
    let mut head = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
}

/// Standbild eines Videos über die Shell (installierte Codecs, wie die Explorer-Miniaturen).
#[cfg(windows)]
fn video_frame(path: &Path) -> Result<Option<DynamicImage>> {
    crate::video::thumbnail(path, SCREEN_SIZE).map(Some)
}

#[cfg(not(windows))]
fn video_frame(_path: &Path) -> Result<Option<DynamicImage>> {
    Ok(None)
}

/// Dekodiert ein PNG; Transparenz wird auf Weiß gelegt.
pub fn decode_png(path: &Path) -> Result<DynamicImage> {
    let file = std::fs::File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    let img = image::ImageReader::with_format(std::io::BufReader::new(file), image::ImageFormat::Png).decode()?;
    if !img.color().has_alpha() {
        return Ok(img);
    }
    let mut rgba = img.into_rgba8();
    for p in rgba.pixels_mut() {
        let a = p[3] as u32;
        for c in 0..3 {
            p[c] = ((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
    Ok(DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgba).into_rgb8()))
}

/// Dekodiert das Original: JPEG, eingebettetes JPEG eines RAW oder PNG; `None` bei anderen Formaten.
/// Bei Videos das Vorschaubild der Windows-Shell (unter macOS/Linux `None`).
pub fn decode_source(path: &Path) -> Result<Option<DynamicImage>> {
    if crate::group::is_video(path) {
        return video_frame(path);
    }
    if let Some(bytes) = source_jpeg(path)? {
        return decode_jpeg(&bytes).map(Some);
    }
    if is_png(path) {
        return decode_png(path).map(Some);
    }
    Ok(None)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Created,
    Unsupported,
}

/// Erzeugt Miniatur und Bildschirmvorschau für eine Datei (Ort siehe [`preview_paths`]).
pub fn generate(path: &Path) -> Result<Outcome> {
    let Some((thumb, screen)) = render(path)? else { return Ok(Outcome::Unsupported) };
    let (thumb_path, screen_path) = preview_paths(path);
    create_cache_dir(&thumb_path)?;
    write_jpeg(&screen, &screen_path, 88)?;
    write_jpeg(&thumb, &thumb_path, 82)?;
    Ok(Outcome::Created)
}

/// Erzeugt nur die Miniatur (schnell: keine 2560-px-JPEG kodieren und schreiben).
/// Die Bildschirmvorschau zieht [`generate_screen`] später nach.
pub fn generate_thumb(path: &Path) -> Result<Outcome> {
    let Some(img) = decode_source(path).with_context(|| format!("{} dekodieren", path.display()))? else { return Ok(Outcome::Unsupported) };
    let (thumb_path, _) = preview_paths(path);
    create_cache_dir(&thumb_path)?;
    write_jpeg(&img.thumbnail(THUMB_SIZE, THUMB_SIZE), &thumb_path, 82)?;
    Ok(Outcome::Created)
}

/// Erzeugt die Bildschirmvorschau (und die Miniatur, falls sie fehlt). Ist die
/// Bildschirmvorschau schon da, passiert nichts.
pub fn generate_screen(path: &Path) -> Result<Outcome> {
    let (thumb_path, screen_path) = preview_paths(path);
    if screen_path.is_file() {
        return Ok(Outcome::Created);
    }
    let Some((thumb, screen)) = render(path)? else { return Ok(Outcome::Unsupported) };
    create_cache_dir(&screen_path)?;
    write_jpeg(&screen, &screen_path, 88)?;
    if !thumb_path.is_file() {
        write_jpeg(&thumb, &thumb_path, 82)?;
    }
    Ok(Outcome::Created)
}

/// Miniatur und Bildschirmvorschau nur im Speicher (`None` = Format ohne Vorschau).
pub fn render(path: &Path) -> Result<Option<(DynamicImage, DynamicImage)>> {
    let Some(img) = decode_source(path).with_context(|| format!("{} dekodieren", path.display()))? else { return Ok(None) };
    let screen = if img.width().max(img.height()) > SCREEN_SIZE { img.thumbnail(SCREEN_SIZE, SCREEN_SIZE) } else { img };
    let thumb = screen.thumbnail(THUMB_SIZE, THUMB_SIZE);
    Ok(Some((thumb, screen)))
}

// ---------------------------------------------------------------------------
// Ausgeblendete Inhalte nie auf die Platte
// ---------------------------------------------------------------------------

/// Liste der ausgeblendeten Ordner/Aufnahmen, höchstens so alt (danach neu gelesen).
const PRIVATE_TTL: std::time::Duration = std::time::Duration::from_secs(20);

static PRIVATE: std::sync::Mutex<Option<(std::time::Instant, std::sync::Arc<crate::hidden::Hidden>)>> = std::sync::Mutex::new(None);

fn hidden() -> std::sync::Arc<crate::hidden::Hidden> {
    let mut g = PRIVATE.lock().unwrap();
    if let Some((at, h)) = g.as_ref()
        && at.elapsed() < PRIVATE_TTL
    {
        return h.clone();
    }
    let h = std::sync::Arc::new(load_hidden_readonly());
    *g = Some((std::time::Instant::now(), h.clone()));
    h
}

/// Liest die ausgeblendeten Inhalte nur lesend (ohne Migration/Anlegen der Library).
fn load_hidden_readonly() -> crate::hidden::Hidden {
    let path = crate::paths::library_path();
    if !path.is_file() {
        return Default::default();
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match rusqlite::Connection::open_with_flags(&path, flags).map_err(anyhow::Error::from).and_then(|c| {
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        crate::hidden::Hidden::load(&c)
    }) {
        Ok(h) => h,
        Err(e) => {
            log::warn!("Ausgeblendete Inhalte lesen: {e:#}");
            Default::default()
        }
    }
}

/// Gehört die Datei zu einem ausgeblendeten Ordner oder einer Aufnahme eines
/// ausgeblendeten statischen Albums? Dann liegen Vorschau und Gesichtsausschnitte nicht im gemeinsamen Cache.
pub fn is_private(path: &Path) -> bool {
    hidden().file_hidden(path)
}

/// Nach Änderungen an ausgeblendeten Ordnern oder Alben (auch neuen Album-Einträgen) aufrufen: Liste neu
/// lesen. Vorhandene Vorschauen verschiebt [`relocate_private`].
pub fn private_changed() {
    *PRIVATE.lock().unwrap() = None;
}

/// Verschiebt Vorschauen und Gesichtsausschnitte aller ausgeblendeten Aufnahmen aus dem
/// gemeinsamen Cache in deren versteckten Ordner beim Foto (geht das nicht, z. B. Datenträger
/// schreibgeschützt, wird die Datei gelöscht). Gibt die Anzahl behandelter Dateien zurück.
pub fn relocate_private(lib: &crate::library::Library) -> Result<usize> {
    private_changed();
    let hidden = crate::hidden::group_hidden_sql("f");
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    {
        let mut st = lib.conn.prepare(&format!("SELECT f.path FROM files f WHERE {hidden}"))?;
        for p in st.query_map([], |r| r.get::<_, String>(0))?.filter_map(|r| r.ok()) {
            let p = PathBuf::from(p);
            let (ct, cs) = central_preview_paths(&p);
            let (pt, ps) = private_preview_paths(&p);
            moves.push((ct, pt));
            moves.push((cs, ps));
        }
    }
    {
        let mut st = lib.conn.prepare(&format!("SELECT f.path, f.x, f.y, f.w, f.h FROM faces f WHERE {hidden}"))?;
        let rows = st.query_map([], |r| {
            let bx = crate::faces::FaceBox { x: r.get::<_, f64>(1)? as f32, y: r.get::<_, f64>(2)? as f32, w: r.get::<_, f64>(3)? as f32, h: r.get::<_, f64>(4)? as f32 };
            let p = PathBuf::from(r.get::<_, String>(0)?);
            Ok((crate::faces::central_crop_path(&p, &bx), crate::faces::private_crop_path(&p, &bx)))
        })?;
        moves.extend(rows.filter_map(|r| r.ok()));
    }
    let mut n = 0;
    for (from, to) in moves {
        if !from.is_file() {
            continue;
        }
        let moved = !to.parent().is_some_and(|d| !d.exists() && create_cache_dir(&to).is_err())
            && (std::fs::rename(&from, &to).is_ok() || (std::fs::copy(&from, &to).is_ok() && std::fs::remove_file(&from).is_ok()));
        if !moved {
            let _ = std::fs::remove_file(&from);
        }
        n += 1;
    }
    if n > 0 {
        log::info!("{n} Vorschauen/Gesichtsausschnitte ausgeblendeter Aufnahmen aus dem gemeinsamen Cache genommen");
    }
    Ok(n)
}

fn write_jpeg(img: &DynamicImage, path: &Path, quality: u8) -> Result<()> {
    // Eigener Name je Prozess und Aufruf: fotoSync und fotoRating können dieselbe
    // Vorschau gleichzeitig erzeugen; mit gemeinsamem Namen schriebe einer in die halbe
    // Datei des anderen.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{seq}.tmp", std::process::id()));
    let res = (|| -> Result<()> {
        {
            let file = std::fs::File::create(&tmp)?;
            let mut w = std::io::BufWriter::new(file);
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, quality);
            img.to_rgb8().write_with_encoder(enc)?;
            std::io::Write::flush(&mut w)?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        // Hat ein anderer Prozess sie inzwischen geschrieben, ist das Ziel erreicht
        if path.is_file() {
            return Ok(());
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_decodes_with_white_background() {
        let d = std::env::temp_dir().join(format!("fotocore-png-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("bild.png");
        let mut img = image::RgbaImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.save(&p).unwrap();
        assert!(is_png(&p));
        let dec = decode_source(&p).unwrap().unwrap().to_rgb8();
        assert_eq!((dec.width(), dec.height()), (4, 2));
        assert_eq!(dec.get_pixel(0, 0).0, [255, 0, 0]);
        // durchsichtig -> weiß
        assert_eq!(dec.get_pixel(1, 1).0, [255, 255, 255]);
        // weder PNG noch JPEG -> nicht unterstützt
        let txt = d.join("x.png");
        std::fs::write(&txt, b"kein bild").unwrap();
        assert!(!is_png(&txt));
        assert!(decode_source(&txt).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn thumb_first_then_screen() {
        let d = std::env::temp_dir().join(format!("fotocore-stages-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("gross.png");
        image::RgbImage::from_pixel(3000, 2000, image::Rgb([10, 200, 30])).save(&p).unwrap();
        let (t, s) = preview_paths(&p);
        let _ = (std::fs::remove_file(&t), std::fs::remove_file(&s));

        assert_eq!(generate_thumb(&p).unwrap(), Outcome::Created);
        assert!(t.is_file() && !s.is_file(), "nur die Miniatur");
        let thumb = decode_jpeg(&std::fs::read(&t).unwrap()).unwrap();
        assert_eq!(thumb.width(), THUMB_SIZE);

        assert_eq!(generate_screen(&p).unwrap(), Outcome::Created);
        let screen = decode_jpeg(&std::fs::read(&s).unwrap()).unwrap();
        assert_eq!(screen.width(), SCREEN_SIZE);

        // Bildschirmvorschau allein bringt die fehlende Miniatur mit
        std::fs::remove_file(&t).unwrap();
        std::fs::remove_file(&s).unwrap();
        assert_eq!(generate_screen(&p).unwrap(), Outcome::Created);
        assert!(t.is_file() && s.is_file());

        // keine Reste temporärer Dateien
        let leftovers = std::fs::read_dir(t.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(&*t.file_stem().unwrap().to_string_lossy().replace("_t", "")) && e.path().extension().is_some_and(|x| x == "tmp"))
            .count();
        assert_eq!(leftovers, 0);

        let unsupported = d.join("x.txt");
        std::fs::write(&unsupported, b"kein bild").unwrap();
        assert_eq!(generate_thumb(&unsupported).unwrap(), Outcome::Unsupported);
        assert_eq!(generate_screen(&unsupported).unwrap(), Outcome::Unsupported);

        let _ = (std::fs::remove_file(&t), std::fs::remove_file(&s));
        let _ = std::fs::remove_dir_all(&d);
    }
}
