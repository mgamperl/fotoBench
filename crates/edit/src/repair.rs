//! Beschädigte JPEGs reparieren (Bruchstelle mit Versatz und Farbstich).
//!
//! Fehlen in einer JPEG-Datei ein paar Bytes oder sind sie verfälscht (defekte Platte,
//! abgebrochene Wiederherstellung), verliert der Decoder an dieser Stelle den Takt: Ab der
//! Bruchstelle ist der Rest des Bildes um ein paar Blöcke **seitlich verschoben** (die Blöcke
//! laufen zeilenweise weiter, was rechts hinausfällt, erscheint links eine Blockzeile tiefer)
//! und hat einen **gleichbleibenden Farbstich**, weil die Gleichanteile der Blöcke nur als
//! Differenz zum Vorgänger gespeichert sind und der Fehler bis zum Ende mitläuft.
//!
//! Einstieg [`repair_path`]: Baseline-JPEGs werden verlustfrei in den DCT-Daten repariert
//! ([`crate::jpegfix`]); sonst (andere Formate, progressive JPEGs, schon neu gespeicherte
//! Kopien) wird auf den dekodierten Pixeln gearbeitet ([`repair`]). Beide nutzen dieselbe
//! Suche [`detect`] auf einem [`Grid`] – Pixel oder Gleichanteile der 8×8-Blöcke:
//! 1. Bruchzeile: die Zeile, deren Farbe sich über (mindestens die halbe) Breite am
//!    einheitlichsten von der Zeile darüber unterscheidet (Quartile der Differenz).
//! 2. Versatz und Farbstich: die Verschiebung, bei der die Zeile unter dem Bruch nach Abzug
//!    eines festen Farbstichs am besten an die Zeile darüber passt. Gezählt werden nur
//!    springende Spalten und davon die besser passende Hälfte.
//! 3. Blockhöhe (für den Umbruch am Rand; aus dem Dateikopf oder an den Nähten geschätzt) und
//!    Bruchspalte, falls der Fehler mitten in einer Blockzeile beginnt.
//! 4. Ab der Bruchstelle alles zurückschieben und den Farbstich abziehen. Verlorene Blöcke
//!    werden mit der Zeile darüber aufgefüllt; auf den Pixeln werden Farbanteile, die der
//!    Decoder schon auf 0 bzw. 255 abgeschnitten hatte, aus heilen Bildteilen geschätzt.
//!
//! Danach wird unterhalb erneut gesucht (mehrere Bruchstellen). Angenommen wird ein Bruch nur,
//! wenn die Nähte danach deutlich glatter sind; sonst gilt das Bild als heil.

use image::{DynamicImage, RgbImage};

/// Bild als Raster aus drei Kanälen: Pixel (R, G, B, 0..255, abgeschnitten) oder – für die
/// verlustfreie JPEG-Reparatur – Gleichanteile der Blöcke (Y, Cb, Cr, nicht begrenzt).
#[derive(Clone)]
pub struct Grid {
    pub w: u32,
    pub h: u32,
    pub data: Vec<[i32; 3]>,
    /// Werte sind auf 0..255 begrenzt (Pixel); dann werden abgeschnittene Anteile geschätzt.
    pub clamp: bool,
}

impl Grid {
    pub fn from_rgb(img: &RgbImage) -> Grid {
        let data = img.pixels().map(|p| [p.0[0] as i32, p.0[1] as i32, p.0[2] as i32]).collect();
        Grid { w: img.width(), h: img.height(), data, clamp: true }
    }

    pub fn to_rgb(&self) -> RgbImage {
        let raw = self.data.iter().flat_map(|p| p.map(|v| v.clamp(0, 255) as u8)).collect();
        RgbImage::from_raw(self.w, self.h, raw).unwrap_or_default()
    }

    pub fn width(&self) -> u32 {
        self.w
    }

    pub fn height(&self) -> u32 {
        self.h
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    fn set(&mut self, x: u32, y: u32, v: [i32; 3]) {
        let i = y as usize * self.w as usize + x as usize;
        self.data[i] = v;
    }

    fn limit(&self, v: i32) -> i32 {
        if self.clamp { v.clamp(0, 255) } else { v }
    }
}

/// Eine gefundene und behobene Bruchstelle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Damage {
    /// erste beschädigte Pixelzeile (Oberkante der Blockzeile)
    pub row: u32,
    /// erste beschädigte Spalte in dieser Blockzeile (meist 0)
    pub col: u32,
    /// Versatz in Pixeln: der Inhalt erscheint um so viel zu weit links (negativ: rechts)
    pub shift: i32,
    /// Höhe einer Blockzeile in Pixeln (für den Umbruch am Rand)
    pub band: u32,
    /// Farbstich, der abgezogen wurde (R, G, B)
    pub offset: [i32; 3],
}

/// Vorgaben für die Suche.
#[derive(Debug, Clone, Copy)]
pub struct Opts {
    /// Höhe einer Blockzeile, wenn bekannt
    pub band: Option<u32>,
    /// `band` stimmt sicher (Raster der Blöcke selbst): nur Brüche an Blockzeilen, keine
    /// anderen Höhen probieren
    pub exact: bool,
    /// Versatz und Bruchspalte nur in Vielfachen davon (Breite eines Blocks im Raster)
    pub unit: u32,
}

impl Opts {
    /// Fertig dekodierte Pixel, Blockhöhe ggf. aus dem Dateikopf.
    pub fn pixels(band: Option<u32>) -> Opts {
        Opts { band, exact: false, unit: 1 }
    }
}

/// Größter Farbstich je Kanal (in Pixelstufen), den die Suche annimmt.
pub const MAX_OFFSET: i32 = 1024;

/// Höchstens so viele Bruchstellen je Bild.
const MAX_BREAKS: usize = 8;

/// Repariert alle gefundenen Bruchstellen. `band` = Höhe einer Blockzeile, wenn bekannt
/// (JPEG: 8 oder 16, siehe [`jpeg_band`]). `None`, wenn nichts gefunden wurde.
pub fn repair(img: &DynamicImage, band: Option<u32>) -> Option<(DynamicImage, Vec<Damage>)> {
    let found = detect_all(img, band);
    if found.is_empty() {
        return None;
    }
    Some((apply_all(img, &found), found))
}

/// Alle Bruchstellen auf den Pixeln suchen (in der Reihenfolge, in der sie behoben werden).
pub fn detect_all(img: &DynamicImage, band: Option<u32>) -> Vec<Damage> {
    let mut rgb = Grid::from_rgb(&img.to_rgb8());
    let mut found = Vec::new();
    if rgb.width() < 16 || rgb.height() < 16 {
        return found;
    }
    while found.len() < MAX_BREAKS {
        // weiter oben kann noch ein schwächerer Bruch liegen: immer wieder von oben suchen
        // (behobene Nähte sind jetzt glatt und werden nicht erneut gefunden)
        let Some(d) = detect(&rgb, 1, Opts::pixels(band)) else { break };
        fix(&mut rgb, &d);
        found.push(d);
    }
    found
}

/// Behebt die Bruchstellen `breaks` nacheinander auf den Pixeln (Transparenz bleibt).
pub fn apply_all(img: &DynamicImage, breaks: &[Damage]) -> DynamicImage {
    let mut rgb = Grid::from_rgb(&img.to_rgb8());
    for d in breaks {
        if d.row < rgb.height() {
            fix(&mut rgb, d);
        }
    }
    let rgb = rgb.to_rgb();
    if img.color().has_alpha() {
        let mut rgba = DynamicImage::ImageRgb8(rgb).to_rgba8();
        // Transparenz des Originals behalten
        if let DynamicImage::ImageRgba8(src) = img {
            for (o, s) in rgba.pixels_mut().zip(src.pixels()) {
                o.0[3] = s.0[3];
            }
        }
        DynamicImage::ImageRgba8(rgba)
    } else {
        DynamicImage::ImageRgb8(rgb)
    }
}

/// Ergebnis von [`repair_path`].
pub struct Repaired {
    /// repariertes Bild (zum Anzeigen und Weiterbearbeiten)
    pub image: DynamicImage,
    /// verlustfrei reparierte JPEG-Datei, wenn das ging (dann diese Bytes speichern)
    pub jpeg: Option<Vec<u8>>,
    /// Anzahl behobener Bruchstellen
    pub breaks: usize,
}

/// Repariert eine Datei: bei Baseline-JPEGs verlustfrei in den DCT-Daten
/// ([`crate::jpegfix`]), sonst – oder wenn dort nichts gefunden wurde – auf den Pixeln.
/// `base` = schon bearbeitetes Bild (dann nur auf den Pixeln). `Ok(None)`: nichts gefunden.
pub fn repair_path(path: &std::path::Path, base: Option<&DynamicImage>) -> anyhow::Result<Option<Repaired>> {
    use anyhow::Context;
    if let Some(img) = base {
        return Ok(repair(img, None).map(|(image, f)| Repaired { image, jpeg: None, breaks: f.len() }));
    }
    let data = std::fs::read(path).with_context(|| format!("{} lesen", path.display()))?;
    if data.starts_with(&[0xFF, 0xD8]) {
        match crate::jpegfix::repair_jpeg(&data) {
            Ok(Some(f)) => {
                let image = fotocore::preview::decode_jpeg(&f.bytes).context("reparierte Datei dekodieren")?;
                return Ok(Some(Repaired { image, jpeg: Some(f.bytes), breaks: f.found.len() }));
            }
            Ok(None) => log::info!("Reparatur: in den JPEG-Daten von {} keine Bruchstelle gefunden, versuche die Pixel", path.display()),
            Err(e) => log::info!("Reparatur: {} nicht verlustfrei ({e:#}), versuche die Pixel", path.display()),
        }
    }
    let img = crate::decode::decode(path)?;
    Ok(repair(&img, jpeg_band(&data)).map(|(image, f)| Repaired { image, jpeg: None, breaks: f.len() }))
}

/// Höhe einer Blockzeile (MCU) aus dem JPEG-Kopf: 8 × größter vertikaler Abtastfaktor.
/// `None` bei anderen Formaten oder unlesbarem Kopf.
pub fn jpeg_band(data: &[u8]) -> Option<u32> {
    if data.get(0..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        // SOF0..SOF15 ohne DHT (C4), JPG (C8), DAC (CC)
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let seg = data.get(i + 4..i + 2 + len)?;
            let n = *seg.get(5)? as usize;
            let mut vmax = 1;
            for c in 0..n {
                let s = *seg.get(6 + c * 3 + 1)?;
                vmax = vmax.max((s & 0x0F) as u32);
            }
            return Some(8 * vmax);
        }
        if marker == 0xDA {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn px(img: &Grid, x: u32, y: u32) -> [i32; 3] {
    img.data[y as usize * img.w as usize + x as usize]
}

fn median(v: &mut [i32]) -> i32 {
    if v.is_empty() {
        return 0;
    }
    let m = v.len() / 2;
    *v.select_nth_unstable(m).1
}

/// Wie stark sich Zeile `y` einheitlich von `y - 1` unterscheidet: je Farbe Summe aus
/// unterem und oberem Quartil der Differenz. Natürliche Kanten gleichen sich dabei aus,
/// ein Farbstich über mindestens die halbe Breite (Bruch mitten in einer Blockzeile) nicht.
fn row_jump(img: &Grid, y: u32) -> i32 {
    let w = img.width();
    let step = (w / 1024).max(1);
    let mut d = [Vec::new(), Vec::new(), Vec::new()];
    let mut x = 0;
    while x < w {
        let (a, b) = (px(img, x, y - 1), px(img, x, y));
        for c in 0..3 {
            d[c].push(b[c] - a[c]);
        }
        x += step;
    }
    d.iter_mut()
        .map(|v| {
            v.sort_unstable();
            (v[v.len() / 4] + v[v.len() * 3 / 4]).abs()
        })
        .sum()
}

/// Häufigster Wert (über ±4 geglättet) – robust, wenn nur ein Teil der Werte passt.
fn mode(v: &[i32]) -> i32 {
    // In den JPEG-Daten (ohne Abschneiden auf 0–255) kann der Farbstich größer als 255 sein
    const R: i32 = MAX_OFFSET;
    const N: usize = (2 * R + 1) as usize;
    let mut hist = vec![0u32; N];
    for &d in v {
        hist[(d.clamp(-R, R) + R) as usize] += 1;
    }
    let mut best = (0, 0u32);
    for i in 0..N {
        let n: u32 = hist[i.saturating_sub(4)..(i + 5).min(N)].iter().sum();
        if n > best.1 {
            best = (i as i32 - R, n);
        }
    }
    // genauer: Median der Werte in der Nähe des Gipfels
    let mut near: Vec<i32> = v.iter().copied().filter(|d| (d - best.0).abs() <= 12).collect();
    if near.is_empty() { best.0 } else { median(&mut near) }
}

/// Kandidaten für die Bruchzeile ab `from`, stärkster Sprung zuerst.
fn find_rows(img: &Grid, from: u32, opts: Opts) -> Vec<(u32, i32)> {
    let h = img.height();
    let mut jumps: Vec<(u32, i32)> = (from.max(2)..h.saturating_sub(1)).map(|y| (y, row_jump(img, y))).collect();
    if opts.exact
        && let Some(b) = opts.band
    {
        jumps.retain(|j| j.0 % b.max(1) == 0);
    }
    // Grundrauschen: typischer Sprung zwischen Nachbarzeilen
    let mut all: Vec<i32> = jumps.iter().map(|j| j.1).collect();
    let noise = median(&mut all);
    jumps.retain(|j| j.1 >= 15 && j.1 >= 4 * noise.max(1));
    jumps.sort_by(|a, b| b.1.cmp(&a.1));
    jumps.truncate(6);
    jumps
}

/// Bruchzeile ab `from` (stärkster einheitlicher Farbsprung), falls es eine gibt.
pub fn find_row(img: &Grid, from: u32) -> Option<u32> {
    find_rows(img, from, Opts::pixels(None)).first().map(|j| j.0)
}

/// Versatz und Farbstich, bei denen die Zeile unter dem Bruch (`y`) am besten an die
/// Zeile darüber anschließt. Gezählt werden nur Spalten, an denen die Naht wirklich springt,
/// und davon die besser passende Hälfte – beginnt der Bruch mitten in der Zeile oder sind
/// Teile beim Dekodieren ganz dunkel geworden, passt der Rest zu keinem Versatz.
fn find_shift(img: &Grid, y: u32, unit: u32) -> (i32, [i32; 3]) {
    shift_at(img, y, unit, Fit::Loose)
}

/// Wie streng [`shift_at`] die Naht vergleicht.
#[derive(Clone, Copy, PartialEq)]
enum Fit {
    /// nur Spalten mit Sprung, davon die besser passende Hälfte (verträgt Brüche mitten in
    /// der Zeile und dunkel gewordene Teile)
    Loose,
    /// alle Spalten, davon 85 %: in großen gleichförmigen Flächen (Wand, Sofa) passt bei
    /// `Loose` jeder Versatz, dann entscheiden die wenigen Kanten
    Strict,
}

/// Beide Schätzungen für den Versatz an Zeile `y` (ohne doppelte); [`detect`] nimmt die,
/// nach der die Naht am glattesten ist.
fn shift_candidates(img: &Grid, y: u32, unit: u32) -> Vec<(i32, [i32; 3])> {
    let mut out = vec![shift_at(img, y, unit, Fit::Loose)];
    let strict = shift_at(img, y, unit, Fit::Strict);
    if strict.0 != out[0].0 {
        out.push(strict);
    }
    out
}

fn shift_at(img: &Grid, y: u32, unit: u32, fit: Fit) -> (i32, [i32; 3]) {
    let w = img.width() as i32;
    let step = (w / 2048).max(1);
    let above: Vec<[i32; 3]> = (0..w).map(|x| px(img, x as u32, y - 1)).collect();
    let below: Vec<[i32; 3]> = (0..w).map(|x| px(img, x as u32, y)).collect();
    let jump = |x: usize| (0..3).map(|c| (above[x][c] - below[x][c]).abs()).sum::<i32>() > 30;
    let mut cols: Vec<i32> = (0..w).step_by(step as usize).filter(|&x| fit == Fit::Strict || jump(x as usize)).collect();
    if (cols.len() as i32) < w / step / 8 {
        cols = (0..w).step_by(step as usize).collect();
    }
    let min_n = (cols.len() / 4).max(8);
    let mut best = (0, [0; 3], f64::MAX);
    let mut d = [Vec::new(), Vec::new(), Vec::new()];
    let mut errs = Vec::new();
    let unit = unit.max(1) as i32;
    for s in (-(w * 3 / 4)..=(w * 3 / 4)).filter(|s| s % unit == 0) {
        for v in d.iter_mut() {
            v.clear();
        }
        for &x in &cols {
            let sx = x - s;
            if sx < 0 || sx >= w {
                continue;
            }
            let (a, b) = (above[x as usize], below[sx as usize]);
            for c in 0..3 {
                d[c].push(b[c] - a[c]);
            }
        }
        let n = d[0].len();
        if n < min_n {
            continue;
        }
        let off = [mode(&d[0]), mode(&d[1]), mode(&d[2])];
        errs.clear();
        errs.extend((0..n).map(|i| (0..3).map(|c| (d[c][i] - off[c]).abs()).sum::<i32>()));
        let keep = match fit {
            Fit::Loose => n.div_ceil(2),
            Fit::Strict => (n * 17).div_ceil(20),
        };
        errs.select_nth_unstable(keep - 1);
        let e = errs[..keep].iter().map(|&v| v as f64).sum::<f64>() / keep as f64;
        // kleine Verschiebungen leicht bevorzugen (gleich gute Treffer bei Wiederholungen)
        let e = e * (1.0 + 0.05 * (s.abs() as f64 / w as f64));
        if e < best.2 {
            best = (s, off, e);
        }
    }
    (best.0, best.1)
}

/// Quelle des reparierten Pixels `(x, y)` im beschädigten Bild, `None` = verloren.
fn source(d: &Damage, w: u32, h: u32, x: u32, y: u32) -> Option<(u32, u32)> {
    let band = d.band.max(1) as i64;
    let (w, x) = (w as i64, x as i64);
    let rel = y as i64 - d.row as i64;
    let (t, dy) = (rel.div_euclid(band), rel.rem_euclid(band));
    let l = t * w + x - d.shift as i64;
    if l < d.col as i64 {
        return None;
    }
    let (st, sx) = (l.div_euclid(w), l.rem_euclid(w));
    let sy = d.row as i64 + st * band + dy;
    (sy >= 0 && sy < h as i64).then_some((sx as u32, sy as u32))
}

/// Liegt `(x, y)` im beschädigten Bereich (ab der Bruchstelle)?
fn damaged(d: &Damage, x: u32, y: u32) -> bool {
    y >= d.row + d.band.max(1) || (y >= d.row && x >= d.col)
}

/// Ab der Bruchstelle zurückschieben und Farbstich abziehen.
pub fn fix(img: &mut Grid, d: &Damage) {
    let (w, h) = img.dimensions();
    let src = img.clone();
    // Farbanteile, die der entgleiste Decoder schon auf 0 bzw. 255 abgeschnitten hat: der
    // wahre Wert liegt irgendwo zwischen 0 und dem korrigierten Wert (bzw. darüber).
    let mut clipped: Vec<(u32, u32, u8)> = Vec::new();
    for y in d.row..h {
        for x in 0..w {
            if !damaged(d, x, y) {
                continue;
            }
            let v = match source(d, w, h, x, y) {
                Some((sx, sy)) => {
                    let p = px(&src, sx, sy);
                    let mut o = [0i32; 3];
                    let mut mask = 0u8;
                    for c in 0..3 {
                        o[c] = img.limit(p[c] - d.offset[c]);
                        if img.clamp && (p[c] <= CLIP && d.offset[c] < -CLIP) || (p[c] >= 255 - CLIP && d.offset[c] > CLIP) {
                            mask |= 1 << c;
                        }
                    }
                    if mask != 0 {
                        clipped.push((x, y, mask));
                    }
                    o
                }
                // verloren: Pixel darüber (schon repariert) übernehmen
                None if y > 0 => px(img, x, y - 1),
                None => [0, 0, 0],
            };
            img.set(x, y, v);
        }
    }
    restore_clipped(img, d, &clipped);
}

/// Bis zu diesem Abstand von 0 bzw. 255 gilt ein Farbanteil als abgeschnitten (JPEG-Rauschen).
const CLIP: i32 = 10;

/// Abgeschnittene Farbanteile aus den übrigen schätzen: Tabelle „bekannte Anteile → fehlende“
/// aus allen heilen Pixeln des Bildes, begrenzt auf den noch möglichen Bereich.
fn restore_clipped(img: &mut Grid, d: &Damage, clipped: &[(u32, u32, u8)]) {
    if clipped.is_empty() {
        return;
    }
    let (w, h) = img.dimensions();
    let mut bad = vec![false; w as usize * h as usize];
    let mut masks = [false; 8];
    for &(x, y, m) in clipped {
        bad[y as usize * w as usize + x as usize] = true;
        masks[m as usize] = true;
    }
    // Schlüssel: bekannte Anteile in 16er-Stufen, fehlende = 0
    let key = |p: [i32; 3], mask: u8| -> usize {
        let k = [0, 1, 2].map(|c| if mask & (1 << c) != 0 { 0 } else { (p[c] / 16) as usize });
        mask as usize * 4096 + k[0] * 256 + k[1] * 16 + k[2]
    };
    let mut table = vec![([0u64; 3], 0u64); 8 * 4096];
    // nur aus der Umgebung der Bruchstelle lernen (ähnliche Motive: Haare, Haut, Hintergrund);
    // das ganze Bild würde von großen Flächen anderer Farbe dominiert
    let (y0, y1) = (d.row.saturating_sub(h / 6), (d.row + h / 6).min(h));
    let step = ((w as u64 * (y1 - y0) as u64 / 400_000) as f64).sqrt().max(1.0) as usize;
    for y in (y0..y1).step_by(step) {
        for x in (0..w).step_by(step) {
            if bad[y as usize * w as usize + x as usize] {
                continue;
            }
            let p = px(img, x, y);
            for m in 1..8u8 {
                if masks[m as usize] {
                    let e = &mut table[key(p, m)];
                    for c in 0..3 {
                        e.0[c] += p[c] as u64;
                    }
                    e.1 += 1;
                }
            }
        }
    }
    for &(x, y, mask) in clipped {
        let mut p = px(img, x, y);
        let guess = Some(&table[key(p, mask)]);
        for c in 0..3 {
            if mask & (1 << c) == 0 {
                continue;
            }
            // möglicher Bereich: unten abgeschnitten → 0..=p, oben → p..=255
            let (lo, hi) = if d.offset[c] < 0 { (0, p[c]) } else { (p[c], 255) };
            let v = match guess {
                Some((sum, n)) if *n > 0 => (sum[c] / n) as i32,
                _ => (lo + hi) / 2,
            };
            p[c] = v.clamp(lo, hi);
        }
        img.set(x, y, p);
    }
}

/// Blockzeilen, an denen ein Versatz die Naht deutlich glättet (stärkste zuerst).
fn shift_rows(img: &Grid, from: u32, opts: Opts) -> Vec<u32> {
    let band = opts.band.unwrap_or(1).max(1);
    let h = img.height();
    let mut found: Vec<(u32, f64)> = Vec::new();
    let mut y = from.max(2).div_ceil(band) * band;
    while y + 2 < h {
        let raw = seam_error(img, y, |x| Some(px(img, x, y)));
        let (s, off) = find_shift(img, y, opts.unit);
        if s != 0 {
            let w = img.width() as i32;
            let shifted = seam_error(img, y, |x| {
                let sx = x as i32 - s;
                (0..w).contains(&sx).then(|| {
                    let p = px(img, sx as u32, y);
                    [0, 1, 2].map(|c| p[c] - off[c])
                })
            });
            if shifted < 0.6 * raw && raw - shifted > 8.0 {
                found.push((y, raw - shifted));
            }
        }
        y += band;
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found.truncate(6);
    found.into_iter().map(|f| f.0).collect()
}

/// Mittlerer Farbunterschied zwischen Zeile `y - 1` und der (gedachten) Zeile `y`, die
/// `pixel` liefert; nur Spalten, für die `pixel` etwas hat.
fn seam_error(img: &Grid, y: u32, pixel: impl Fn(u32) -> Option<[i32; 3]>) -> f64 {
    let w = img.width();
    let (mut sum, mut n) = (0i64, 0i64);
    for x in 0..w {
        if let Some(b) = pixel(x) {
            let a = px(img, x, y - 1);
            sum += (0..3).map(|c| (a[c] - b[c]).abs() as i64).sum::<i64>();
            n += 1;
        }
    }
    if n == 0 { f64::MAX } else { sum as f64 / n as f64 }
}

/// Wie [`fix`], aber nur ein Pixel und ohne Auffüllen (für die Bewertung).
fn fixed_px(img: &Grid, d: &Damage, x: u32, y: u32) -> Option<[i32; 3]> {
    if !damaged(d, x, y) {
        return Some(px(img, x, y));
    }
    let (sx, sy) = source(d, img.width(), img.height(), x, y)?;
    let p = px(img, sx, sy);
    Some([0, 1, 2].map(|c| img.limit(p[c] - d.offset[c])))
}

/// Sucht die nächste Bruchstelle ab Zeile `from`.
pub fn detect(img: &Grid, from: u32, opts: Opts) -> Option<Damage> {
    let (w, h) = img.dimensions();
    let band = opts.band;
    let mut rows: Vec<u32> = find_rows(img, from, opts).into_iter().map(|r| r.0).collect();
    if opts.exact {
        // Im Block-Raster (klein) zusätzlich jede Blockzeile prüfen: Brüche mit reinem
        // Versatz und kaum Farbsprung fallen beim Farbsprung-Kriterium durch.
        for y in shift_rows(img, from, opts) {
            if !rows.contains(&y) {
                rows.push(y);
            }
        }
    }
    for y in rows {
        if y < 2 || y + 2 >= h {
            continue;
        }
        // beide Schätzungen probieren, die mit der glattesten Naht gewinnt
        let mut chosen: Option<(Damage, f64)> = None;
        for (shift, offset) in shift_candidates(img, y, opts.unit) {
            // Blockhöhe: aus dem Dateikopf bzw. geschätzt bevorzugt; verkleinerte oder neu
            // gespeicherte Kopien haben andere Blockzeilen, deshalb auch die übrigen Höhen prüfen.
            let preferred = band.unwrap_or_else(|| guess_band(img, y, shift, offset));
            let mut bands = vec![preferred];
            if !opts.exact {
                bands.extend((4..=32).filter(|&b| b != preferred));
            }
            // Beginnt der Fehler mitten in einer Blockzeile, ist nur ein Teil der Naht kaputt:
            // Bruch in dieser oder der Blockzeile darüber, Spalte nach den Kosten beider Nähte.
            let mut best: Option<(Damage, f64)> = None;
            for band in bands {
                for row in [y.checked_sub(band), Some(y)].into_iter().flatten() {
                    if row < 1 || row + band >= h {
                        continue;
                    }
                    let Some((col, cost)) = best_col(img, Damage { row, col: 0, shift, band, offset }, opts.unit) else { continue };
                    let cost = if band == preferred { cost as f64 * 0.97 } else { cost as f64 };
                    if best.is_none_or(|b| cost < b.1) {
                        best = Some((Damage { row, col, shift, band, offset }, cost));
                    }
                }
            }
            let band = best.map_or(preferred, |b| b.0.band);
            let Some((mut dmg, _)) = best else { continue };
            // Bruch ganz am Ende einer Blockzeile = Anfang der nächsten
            if !opts.exact && dmg.col + 8 >= w && dmg.row + band < h {
                dmg = Damage { row: dmg.row + band, col: 0, ..dmg };
            }
            // Nur annehmen, wenn die Nähte danach deutlich glatter sind.
            // (die untere Naht kann nach dem Verlegen an den Zeilenanfang unter dem Bildrand liegen)
            let seams: Vec<u32> = [dmg.row, dmg.row + band].into_iter().filter(|&r| r < h).collect();
            let before: f64 = seams.iter().map(|&r| seam_error(img, r, |x| Some(px(img, x, r)))).sum();
            let after: f64 = seams
                .iter()
                .map(|&r| seam_error_fixed(img, &dmg, r))
                .sum();
            log::debug!("Reparatur: {dmg:?}, Nähte {before:.1} → {after:.1}");
            if after < 0.6 * before && before - after > 12.0 && chosen.is_none_or(|c: (Damage, f64)| after < c.1) {
                chosen = Some((dmg, after));
            }
        }
        if let Some((dmg, _)) = chosen {
            return Some(dmg);
        }
    }
    None
}

/// Mittlerer Farbunterschied über die Naht `r` nach der Reparatur `d`.
fn seam_error_fixed(img: &Grid, d: &Damage, r: u32) -> f64 {
    let w = img.width();
    let (mut sum, mut n) = (0i64, 0i64);
    for x in 0..w {
        if let (Some(a), Some(b)) = (fixed_px(img, d, x, r - 1), fixed_px(img, d, x, r)) {
            sum += (0..3).map(|c| (a[c] - b[c]).abs() as i64).sum::<i64>();
            n += 1;
        }
    }
    if n == 0 { f64::MAX } else { sum as f64 / n as f64 }
}

/// Beste Bruchspalte für den Bruch in Blockzeile `d.row`: links davon bleibt die Zeile
/// unverändert. Bewertet die Naht oben an der Blockzeile und die zur nächsten.
fn best_col(img: &Grid, d: Damage, unit: u32) -> Option<(u32, i64)> {
    let w = img.width();
    let (r0, r1) = (d.row, d.row + d.band);
    let all = Damage { col: 0, ..d };
    let none = Damage { col: w, ..d };
    let cost = |x: u32, dm: &Damage| -> i64 {
        let e = |r: u32| -> i64 {
            match (fixed_px(img, dm, x, r - 1), fixed_px(img, dm, x, r)) {
                (Some(a), Some(b)) => (0..3).map(|c| (a[c] - b[c]).abs() as i64).sum(),
                // verlorene Pixel: wie eine mittlere Naht zählen
                _ => 60,
            }
        };
        e(r0) + e(r1)
    };
    // links der Spalte: unverändert (Bruch erst rechts), rechts: repariert
    let left: Vec<i64> = (0..w).map(|x| cost(x, &none)).collect();
    let right: Vec<i64> = (0..w).map(|x| cost(x, &all)).collect();
    let mut r: i64 = right.iter().sum();
    let mut l = 0i64;
    let mut best = (0u32, i64::MAX);
    for c in 0..w {
        if c % unit.max(1) == 0 && l + r < best.1 {
            best = (c, l + r);
        }
        l += left[c as usize];
        r -= right[c as usize];
    }
    Some(best)
}

/// Blockhöhe schätzen (verkleinerte Kopien, andere Formate): die, bei der die links bzw.
/// rechts umgebrochenen Blöcke am glattesten an den Rest anschließen.
fn guess_band(img: &Grid, row: u32, shift: i32, offset: [i32; 3]) -> u32 {
    let (w, h) = img.dimensions();
    if shift == 0 || shift.unsigned_abs() >= w {
        return 16;
    }
    // Naht zwischen umgebrochenem Streifen und Rest
    let (xa, xb) = if shift > 0 { (shift as u32 - 1, shift as u32) } else { ((w as i32 + shift) as u32 - 1, (w as i32 + shift) as u32) };
    let mut best = (16, f64::MAX);
    for band in 4..=32u32 {
        let d = Damage { row, col: 0, shift, band, offset };
        let (mut sum, mut n) = (0i64, 0i64);
        let mut y = row + band;
        while y < h && n < 4000 {
            if let (Some(a), Some(b)) = (fixed_px(img, &d, xa, y), fixed_px(img, &d, xb, y)) {
                sum += (0..3).map(|c| (a[c] - b[c]).abs() as i64).sum::<i64>();
                n += 1;
            }
            y += 1;
        }
        if n > 0 {
            let e = sum as f64 / n as f64;
            if e < best.1 {
                best = (band, e);
            }
        }
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Glattes Testbild mit Struktur (Kanten in beide Richtungen).
    fn scene(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            // senkrechte Struktur mit zufälliger Breite, langsam in der Höhe veränderlich
            let h = (x / 5).wrapping_mul(2_654_435_761) >> 27;
            let stripes = h as f32 * (1.0 + (y as f32 * 0.02).sin());
            let wave = ((x as f32 * 0.07).sin() * 40.0) + ((x as f32 * 0.013 + fy * 3.0).cos() * 25.0);
            image::Rgb([
                (60.0 + fx * 120.0 + stripes + wave).clamp(0.0, 255.0) as u8,
                (90.0 + fy * 80.0 + wave * 0.5).clamp(0.0, 255.0) as u8,
                (140.0 - fx * 60.0 + stripes * 0.5).clamp(0.0, 255.0) as u8,
            ])
        })
    }

    /// Beschädigt wie ein entgleister JPEG-Decoder: ab Blockzeile `row`, Spalte `col` um
    /// `shift` Pixel nach links versetzt (Umbruch eine Blockzeile höher) plus Farbstich.
    fn damage(img: &RgbImage, row: u32, col: u32, shift: u32, band: u32, off: [i32; 3]) -> RgbImage {
        let (w, h) = img.dimensions();
        let mut out = img.clone();
        for y in row..h {
            for x in 0..w {
                let t = (y - row) / band;
                if t == 0 && x < col {
                    continue;
                }
                let dy = (y - row) % band;
                let l = (t * w + x + shift) as u64;
                let (st, sx) = ((l / w as u64) as u32, (l % w as u64) as u32);
                let sy = row + st * band + dy;
                let p = if sy < h { img.get_pixel(sx, sy).0 } else { [128, 128, 128] };
                out.put_pixel(x, y, image::Rgb([0, 1, 2].map(|c| (p[c] as i32 + off[c]).clamp(0, 255) as u8)));
            }
        }
        out
    }

    fn mean_error(a: &RgbImage, b: &RgbImage, rows: std::ops::Range<u32>) -> f64 {
        let mut sum = 0i64;
        let mut n = 0i64;
        for y in rows {
            for x in 0..a.width() {
                let (p, q) = (a.get_pixel(x, y).0, b.get_pixel(x, y).0);
                sum += (0..3).map(|c| (p[c] as i64 - q[c] as i64).abs()).sum::<i64>();
                n += 1;
            }
        }
        sum as f64 / n as f64
    }

    /// Großteils gleichförmige Fläche (wie Wand oder Sofa) mit einem kleinen Motiv: Dort passt
    /// beim lockeren Nahtvergleich fast jeder Versatz, die strenge Schätzung muss greifen.
    #[test]
    fn repairs_shift_on_plain_background() {
        let (w, h) = (320, 240);
        let orig = RgbImage::from_fn(w, h, |x, y| {
            // leichtes Rauschen auf grauer Fläche, Motiv nur zwischen x = 140 und 190
            let n = ((x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)) % 5) as u8;
            if (140..190).contains(&x) {
                let v = if (x / 6 + y / 9) % 2 == 0 { 40 } else { 220 };
                image::Rgb([v, v / 2 + 30, 255 - v])
            } else {
                image::Rgb([120 + n, 125 + n, 130 + n])
            }
        });
        let broken = damage(&orig, 96, 0, 40, 16, [-30, 10, 20]);
        let (fixed, found) = repair(&DynamicImage::ImageRgb8(broken), Some(16)).expect("Bruch gefunden");
        assert_eq!((found[0].row, found[0].shift), (96, 40), "{found:?}");
        let fixed = fixed.to_rgb8();
        let e = mean_error(&orig, &fixed, 96..h - 32);
        assert!(e < 8.0, "Restfehler {e:.1}");
    }

    /// Stark verrauschte Fläche: Die Suche darf Nähte unter dem Bildrand nicht ansehen
    /// (stürzte früher mit einem Index außerhalb des Bildes ab).
    #[test]
    fn noisy_plain_image_does_not_panic() {
        let orig = RgbImage::from_fn(320, 240, |x, y| {
            let n = ((x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)) % 31) as u8;
            image::Rgb([120 + n, 125 + n, 130 + n])
        });
        let broken = damage(&orig, 96, 0, 40, 16, [-30, 10, 20]);
        let _ = repair(&DynamicImage::ImageRgb8(broken), Some(16));
    }

    /// In den JPEG-Daten kann der Farbstich größer als 255 Stufen sein (nichts abgeschnitten).
    #[test]
    fn mode_finds_large_offsets() {
        let v: Vec<i32> = (0..100).map(|i| -300 + i % 3).chain([5, 40, -7]).collect();
        assert_eq!(mode(&v), -299);
        // darüber: am Rand des Bereichs
        assert!(mode(&[2000, 2000, 2000]) >= MAX_OFFSET - 8);
    }

    #[test]
    fn repairs_shift_and_color() {
        let orig = scene(320, 240);
        let broken = damage(&orig, 112, 0, 48, 16, [-40, 15, 30]);
        let (fixed, found) = repair(&DynamicImage::ImageRgb8(broken.clone()), Some(16)).expect("Bruch gefunden");
        let d = found[0];
        assert_eq!(d.row, 112, "{d:?}");
        assert_eq!(d.shift, 48, "{d:?}");
        assert_eq!(d.offset, [-40, 15, 30], "{d:?}");
        let fixed = fixed.to_rgb8();
        // außerhalb der letzten (verlorenen) Blockzeile fast gleich dem Original
        let before = mean_error(&orig, &broken, 112..224);
        let after = mean_error(&orig, &fixed, 112..224);
        assert!(after < 3.0 && before > 30.0, "vorher {before:.1}, nachher {after:.1}");
    }

    #[test]
    fn repairs_break_inside_block_row_and_guesses_band() {
        let orig = scene(320, 240);
        let broken = damage(&orig, 96, 160, 32, 16, [25, -20, 10]);
        let (fixed, found) = repair(&DynamicImage::ImageRgb8(broken.clone()), None).expect("Bruch gefunden");
        let d = found[0];
        assert_eq!((d.row, d.shift, d.band), (96, 32, 16), "{d:?}");
        assert!(d.col.abs_diff(160) <= 16, "{d:?}");
        let after = mean_error(&orig, &fixed.to_rgb8(), 112..224);
        assert!(after < 3.0, "nachher {after:.1}");
    }

    #[test]
    fn intact_image_is_left_alone() {
        assert!(repair(&DynamicImage::ImageRgb8(scene(320, 240)), Some(16)).is_none());
    }

    /// Echte Datei reparieren: `FOTOEDIT_REPAIR=<ein.jpg>;<aus.jpg>` (nur von Hand).
    #[test]
    #[ignore]
    fn repair_file() {
        let Ok(arg) = std::env::var("FOTOEDIT_REPAIR") else { return };
        let (src, dest) = arg.split_once(';').expect("ein;aus");
        let t = std::time::Instant::now();
        let r = repair_path(std::path::Path::new(src), None).unwrap().expect("nichts gefunden");
        eprintln!("{} Bruchstellen, verlustfrei: {} in {:?}", r.breaks, r.jpeg.is_some(), t.elapsed());
        match r.jpeg {
            Some(b) => std::fs::write(dest, b).unwrap(),
            None => r.image.save(dest).unwrap(),
        }
    }

    #[test]
    fn band_from_jpeg_header() {
        let img = DynamicImage::ImageRgb8(scene(64, 48));
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        let band = jpeg_band(buf.get_ref());
        assert!(matches!(band, Some(8) | Some(16)), "{band:?}");
        assert_eq!(jpeg_band(b"kein jpeg"), None);
    }
}


