//! Gemeinsame Programmsymbole der Foto-Familie, programmatisch gezeichnet (RGBA, jede Größe).
//!
//! Alle drei Programme folgen dem Stil des fotoViewer-Logos, damit sie in Startmenü und
//! Taskleiste zusammengehörig wirken: dunkle, abgerundete Kachel, darauf ein flaches,
//! farbiges Motiv mit hellen Flächen (ohne Glanz und Schatten).
//!
//! * fotoSync – SD-Karte mit goldenen Kontakten, grüner Kreis mit Sync-Pfeilen
//! * fotoLib – Bibliothek: vier Fotos (2×2) in hellen Rahmen, je eigene Farbe
//! * fotoViewer – Landschaftsbild (Himmel, Sonne, zwei Berge) im hellen Rahmen
//!
//! Nur `std`: Die Datei wird auch per `#[path]` in die `build.rs` der Programme
//! eingebunden (EXE-Symbol), wo `fotocore` nicht verfügbar ist.
#![allow(dead_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Sync,
    Lib,
    Viewer,
    Sims,
}

impl App {
    pub const ALL: [App; 4] = [App::Sync, App::Lib, App::Viewer, App::Sims];

    pub fn name(self) -> &'static str {
        match self {
            App::Sync => "fotoSync",
            App::Lib => "fotoLib",
            App::Viewer => "fotoViewer",
            App::Sims => "fujiSims",
        }
    }
}

/// Symbol als RGBA (`size × size × 4`, nicht vormultipliziert).
pub fn rgba(app: App, size: u32) -> Vec<u8> {
    rgba_badge(app, size, None)
}

/// Wie [`rgba`], mit farbigem Punkt unten rechts (z. B. „beschäftigt“ im Tray).
pub fn rgba_badge(app: App, size: u32, badge: Option<[u8; 3]>) -> Vec<u8> {
    const SS: u32 = 4;
    let s = size as f32;
    let small = size <= 24;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / s;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / s;
                    let px = sample(app, u, v, small, badge);
                    for i in 0..4 {
                        acc[i] += px[i];
                    }
                }
            }
            let n = (SS * SS) as f32;
            let a = acc[3] / n;
            let o = ((y * size + x) * 4) as usize;
            if a > 0.0 {
                for i in 0..3 {
                    out[o + i] = (acc[i] / acc[3]).round().clamp(0.0, 255.0) as u8;
                }
                out[o + 3] = (a * 255.0).round() as u8;
            }
        }
    }
    out
}

/// Ursprüngliches fotoViewer-Logo (vormultipliziert): Landschaftsbild in hellem Rahmen
/// auf dunkler Kachel, Himmel türkis, Berge grün, Sonne gelb.
fn viewer_classic(u: f32, v: f32) -> [f32; 4] {
    let inside = |l: f32, t: f32, r: f32, b: f32, rad: f32| sd_rbox(u - (l + r) / 2.0, v - (t + b) / 2.0, (r - l) / 2.0, (b - t) / 2.0, rad) <= 0.0;
    let rgb = |c: [f32; 3]| [c[0], c[1], c[2], 1.0];
    if !inside(0.02, 0.02, 0.98, 0.98, 0.20) {
        return [0.0; 4];
    }
    let (fl, ft, fr, fb) = (0.10, 0.17, 0.90, 0.83);
    if !inside(fl, ft, fr, fb, 0.05) {
        return rgb([24.0, 32.0, 36.0]);
    }
    let border = 0.045;
    if !inside(fl + border, ft + border, fr - border, fb - border, 0.02) {
        return rgb([232.0, 240.0, 238.0]);
    }
    let mountain = |peak_u: f32, peak_v: f32, base_v: f32, half: f32| v >= peak_v + (u - peak_u).abs() / half * (base_v - peak_v);
    let base = fb - border;
    if mountain(0.64, 0.42, base, 0.30) {
        let t = ((v - 0.42) / (base - 0.42)).clamp(0.0, 1.0);
        return rgb(lerp3([60.0, 200.0, 170.0], [20.0, 120.0, 110.0], t));
    }
    if mountain(0.38, 0.52, base, 0.26) {
        let t = ((v - 0.52) / (base - 0.52)).clamp(0.0, 1.0);
        return rgb(lerp3([110.0, 215.0, 120.0], [40.0, 150.0, 80.0], t));
    }
    if (u - 0.36).powi(2) + (v - 0.36).powi(2) <= 0.065f32.powi(2) {
        return rgb([255.0, 214.0, 102.0]);
    }
    let t = ((v - ft) / (fb - ft)).clamp(0.0, 1.0);
    rgb(lerp3([20.0, 150.0, 160.0], [120.0, 215.0, 210.0], t))
}

const DARK: [f32; 3] = [24.0, 32.0, 36.0];
const LIGHT: [f32; 3] = [232.0, 240.0, 238.0];
const SUN: [f32; 3] = [255.0, 214.0, 102.0];

/// Farbe an (u, v) ∈ [0,1]² (v nach unten), mit optionalem Punkt unten rechts.
fn sample(app: App, u: f32, v: f32, small: bool, badge: Option<[u8; 3]>) -> [f32; 4] {
    if let Some(b) = badge {
        let d = ((u - 0.80).powi(2) + (v - 0.80).powi(2)).sqrt();
        if d <= 0.15 {
            return [b[0] as f32, b[1] as f32, b[2] as f32, 1.0];
        }
        if d <= 0.20 {
            return [LIGHT[0], LIGHT[1], LIGHT[2], 1.0];
        }
    }
    match app {
        App::Viewer => viewer_classic(u, v),
        App::Sync => tile(u, v, |u, v| sync_card(u, v, small)),
        App::Lib => tile(u, v, |u, v| library(u, v, small)),
        App::Sims => tile(u, v, |u, v| sliders(u, v, small)),
    }
}

/// Dunkle, abgerundete Kachel (wie beim fotoViewer-Logo) mit Motiv darauf.
fn tile(u: f32, v: f32, motif: impl Fn(f32, f32) -> Option<[f32; 3]>) -> [f32; 4] {
    if sd_rbox(u - 0.5, v - 0.5, 0.48, 0.48, 0.20) > 0.0 {
        return [0.0; 4];
    }
    let c = motif(u, v).unwrap_or(DARK);
    [c[0], c[1], c[2], 1.0]
}

/// fotoSync: helle SD-Karte mit goldenen Kontakten, unten rechts ein grüner Kreis
/// (Grün der fotoViewer-Berge) mit zwei hellen Sync-Pfeilen.
fn sync_card(u: f32, v: f32, small: bool) -> Option<[f32; 3]> {
    // Sync-Kreis (oben), dunkler Ring trennt ihn von der Karte
    let (bx, by, br) = if small { (0.66, 0.66, 0.24) } else { (0.66, 0.67, 0.20) };
    let d = ((u - bx).powi(2) + (v - by).powi(2)).sqrt();
    if d <= br + 0.04 {
        if d > br {
            return Some(DARK);
        }
        let (r, w) = (br * 0.56, if small { 0.035 } else { 0.024 });
        let mut a = sd_arc(u - bx, v - by, r, w, 0.0, 140.0).min(sd_arc(u - bx, v - by, r, w, 180.0, 320.0));
        for end in [140.0f32, 320.0] {
            let t = end.to_radians();
            let (nx, ny) = (t.cos(), t.sin());
            let (px, py) = (bx + r * nx, by + r * ny);
            let w2 = if small { 0.07 } else { 0.052 };
            let len = if small { 0.08 } else { 0.065 };
            a = a.min(sd_triangle((u, v), (px + nx * w2, py + ny * w2), (px - nx * w2, py - ny * w2), (px - ny * len, py + nx * len)));
        }
        if a <= 0.0 {
            return Some(LIGHT);
        }
        let t = ((v - (by - br)) / (2.0 * br)).clamp(0.0, 1.0);
        return Some(lerp3([110.0, 215.0, 120.0], [40.0, 150.0, 80.0], t));
    }
    // SD-Karte mit abgeschrägter Ecke oben rechts
    let (c0, c1, d0, d1) = if small { (0.12, 0.66, 0.08, 0.86) } else { (0.16, 0.64, 0.12, 0.84) };
    let notch = 0.13;
    let in_card = sd_rbox(u - (c0 + c1) / 2.0, v - (d0 + d1) / 2.0, (c1 - c0) / 2.0, (d1 - d0) / 2.0, 0.045) <= 0.0 && (u - (c1 - notch)) <= (v - d0);
    if !in_card {
        return None;
    }
    // Kontakte
    let (n, kw, step) = if small { (3, 0.07, 0.13) } else { (4, 0.05, 0.085) };
    for k in 0..n {
        let kx = c0 + 0.07 + k as f32 * step;
        if u >= kx && u <= kx + kw && v >= d0 + 0.07 && v <= d0 + if small { 0.24 } else { 0.2 } && kx + kw <= c1 - notch + 0.03 {
            return Some(SUN);
        }
    }
    Some(LIGHT)
}

/// fotoLib: vier Fotos im Raster (2×2), helle Rahmen, Inhalt in den Farben der Familie
/// (Türkis wie der fotoViewer-Himmel, Gold/Orange, Blau wie das fotoSync-Objektiv, Grün).
fn library(u: f32, v: f32, small: bool) -> Option<[f32; 3]> {
    let (lo, hi, gap) = if small { (0.12, 0.88, 0.06) } else { (0.16, 0.84, 0.06) };
    let cell = (hi - lo - gap) / 2.0;
    let border = if small { 0.035 } else { 0.03 };
    let colors = [
        ([20.0, 150.0, 160.0], [120.0, 215.0, 210.0]),
        ([255.0, 216.0, 92.0], [236.0, 118.0, 24.0]),
        ([120.0, 190.0, 255.0], [30.0, 96.0, 205.0]),
        ([110.0, 215.0, 120.0], [40.0, 150.0, 80.0]),
    ];
    for (i, (top, bottom)) in colors.iter().enumerate() {
        let x0 = lo + (i % 2) as f32 * (cell + gap);
        let y0 = lo + (i / 2) as f32 * (cell + gap);
        let (cx, cy, h) = (x0 + cell / 2.0, y0 + cell / 2.0, cell / 2.0);
        if sd_rbox(u - cx, v - cy, h, h, 0.045) > 0.0 {
            continue;
        }
        if sd_rbox(u - cx, v - cy, h - border, h - border, 0.02) > 0.0 {
            return Some(LIGHT);
        }
        let t = ((v - y0) / cell).clamp(0.0, 1.0);
        // kleiner Berg unten im Bild (wie im fotoViewer-Logo), etwas dunkler
        if !small {
            let (pu, pv, base) = (x0 + cell * (if i % 2 == 0 { 0.62 } else { 0.38 }), y0 + cell * 0.45, y0 + cell);
            if v >= pv + (u - pu).abs() / (cell * 0.55) * (base - pv) {
                let dark = if top.iter().sum::<f32>() < bottom.iter().sum::<f32>() { top } else { bottom };
                return Some(lerp3(*dark, [0.0; 3], 0.22));
            }
        }
        return Some(lerp3(*top, *bottom, t));
    }
    None
}

/// fujiSims: drei Regler übereinander, Knöpfe in den Farben der Familie (Gold, Türkis, Grün).
fn sliders(u: f32, v: f32, small: bool) -> Option<[f32; 3]> {
    let (r, line) = if small { (0.115, 0.03) } else { (0.095, 0.02) };
    let knobs = [
        (0.28, 0.64, [255.0, 216.0, 92.0], [236.0, 118.0, 24.0]),
        (0.50, 0.36, [120.0, 215.0, 210.0], [20.0, 150.0, 160.0]),
        (0.72, 0.56, [110.0, 215.0, 120.0], [40.0, 150.0, 80.0]),
    ];
    for (y, x, top, bottom) in knobs {
        let d = sd_circle(u - x, v - y, r);
        if d <= 0.0 {
            return Some(lerp3(top, bottom, ((v - y + r) / (2.0 * r)).clamp(0.0, 1.0)));
        }
        // dunkler Ring trennt den Knopf von der Schiene
        if d <= 0.03 {
            return None;
        }
        if sd_rbox(u - 0.5, v - y, 0.34, line, line) <= 0.0 {
            return Some(LIGHT);
        }
    }
    None
}

// ---- Abstandsfunktionen ----

fn sd_circle(px: f32, py: f32, r: f32) -> f32 {
    (px * px + py * py).sqrt() - r
}

/// Abgerundetes Rechteck um (0,0) mit halben Kantenlängen `hx`, `hy`.
fn sd_rbox(px: f32, py: f32, hx: f32, hy: f32, rad: f32) -> f32 {
    let qx = px.abs() - hx + rad;
    let qy = py.abs() - hy + rad;
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

/// Kreisbogen (Radius `r`, halbe Strichbreite `w`, runde Enden) von `a0`° bis `a1`°.
fn sd_arc(px: f32, py: f32, r: f32, w: f32, a0: f32, a1: f32) -> f32 {
    let mut ang = py.atan2(px).to_degrees();
    if ang < a0 {
        ang += 360.0;
    }
    if ang <= a1 {
        return ((px * px + py * py).sqrt() - r).abs() - w;
    }
    let end = |deg: f32| {
        let a = deg.to_radians();
        sd_circle(px - r * a.cos(), py - r * a.sin(), w)
    };
    end(a0).min(end(a1))
}

/// Dreieck (Inigo Quilez' `sdTriangle`).
fn sd_triangle(p: (f32, f32), p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let sub = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0, a.1 - b.1);
    let dot = |a: (f32, f32), b: (f32, f32)| a.0 * b.0 + a.1 * b.1;
    let (e0, e1, e2) = (sub(p1, p0), sub(p2, p1), sub(p0, p2));
    let (v0, v1, v2) = (sub(p, p0), sub(p, p1), sub(p, p2));
    let proj = |v: (f32, f32), e: (f32, f32)| {
        let h = (dot(v, e) / dot(e, e)).clamp(0.0, 1.0);
        (v.0 - e.0 * h, v.1 - e.1 * h)
    };
    let (q0, q1, q2) = (proj(v0, e0), proj(v1, e1), proj(v2, e2));
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot(q0, q0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot(q1, q1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot(q2, q2), s * (v2.0 * e2.1 - v2.1 * e2.0));
    let dx = d0.0.min(d1.0).min(d2.0);
    let dy = d0.1.min(d1.1).min(d2.1);
    -dx.sqrt() * dy.signum()
}

/// Fünfzackiger Stern, Spitze oben (Inigo Quilez' `sdStar5`).
fn sd_star5(mut px: f32, mut py: f32, r: f32, rf: f32) -> f32 {
    let k1 = (0.809_017_f32, -0.587_785_f32);
    let k2 = (-k1.0, k1.1);
    px = px.abs();
    let d1 = (k1.0 * px + k1.1 * py).max(0.0);
    px -= 2.0 * d1 * k1.0;
    py -= 2.0 * d1 * k1.1;
    let d2 = (k2.0 * px + k2.1 * py).max(0.0);
    px -= 2.0 * d2 * k2.0;
    py -= 2.0 * d2 * k2.1;
    px = px.abs();
    py -= r;
    let ba = (rf * -k1.1, rf * k1.0 - 1.0);
    let h = ((px * ba.0 + py * ba.1) / (ba.0 * ba.0 + ba.1 * ba.1)).clamp(0.0, r);
    let (dx, dy) = (px - ba.0 * h, py - ba.1 * h);
    (dx * dx + dy * dy).sqrt() * (py * ba.0 - px * ba.1).signum()
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Windows-`.ico` mit mehreren Größen (32-Bit-BMP-Einträge).
pub fn ico(app: App, sizes: &[u32]) -> Vec<u8> {
    let mut images: Vec<Vec<u8>> = Vec::new();
    for &n in sizes {
        let px = rgba(app, n);
        let mask_row = (n as usize).div_ceil(32) * 4;
        let mut b = Vec::new();
        // BITMAPINFOHEADER; Höhe doppelt (Farbe + UND-Maske)
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&(n as i32).to_le_bytes());
        b.extend_from_slice(&((n * 2) as i32).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&((n * n * 4) as u32 + (mask_row * n as usize) as u32).to_le_bytes());
        b.extend_from_slice(&[0u8; 16]);
        for y in (0..n as usize).rev() {
            for x in 0..n as usize {
                let o = (y * n as usize + x) * 4;
                b.extend_from_slice(&[px[o + 2], px[o + 1], px[o], px[o + 3]]);
            }
        }
        b.extend(std::iter::repeat_n(0u8, mask_row * n as usize));
        images.push(b);
    }
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&n, img) in sizes.iter().zip(&images) {
        let dim = if n >= 256 { 0 } else { n as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(img.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for img in images {
        ico.extend_from_slice(&img);
    }
    ico
}

/// Größen für die EXE-Symbole.
pub const ICO_SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
