//! Verlustfreie Reparatur beschädigter Baseline-JPEGs direkt in den DCT-Daten.
//!
//! Die Pixel-Reparatur ([`crate::repair`]) kann nur zurückholen, was der Decoder nicht schon
//! auf Schwarz oder Weiß abgeschnitten hat. Hier wird stattdessen die Datei selbst gelesen:
//! 1. Kopf zerlegen, Huffman-Daten in die Koeffizienten jedes Blocks dekodieren (wie ein
//!    normaler Decoder, der nach einem Fehler einfach weiterliest; ungültige Codes beenden nur
//!    den Block).
//! 2. Aus den Gleichanteilen (Mittelwert je 8×8-Block in Y, Cb, Cr) ein kleines Raster bauen
//!    und darauf mit [`crate::repair::detect`] Bruchstelle, Versatz und Farbstich suchen – in
//!    ganzen Blockzeilen und MCUs.
//! 3. Ab dem Bruch die MCUs zurückschieben und den Gleichanteil je Farbkanal korrigieren.
//!    Verlorene MCUs bekommen den Inhalt der MCU darüber.
//! 4. Mit eigenen, optimalen Huffman-Tabellen neu schreiben. Alle übrigen Segmente (EXIF,
//!    Farbprofil, Quantisierung …) bleiben Byte für Byte erhalten; es wird nichts neu
//!    komprimiert, die Bildqualität bleibt also gleich.
//!
//! Progressive und verlustfreie JPEGs werden nicht unterstützt (Fehler; dann bleibt die
//! Pixel-Reparatur).

use anyhow::{Context, Result, bail};

use crate::repair::{Damage, Grid, Opts};

/// Reihenfolge der Koeffizienten im Datenstrom (Zickzack → natürliche Lage).
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Ein Block: 64 Koeffizienten in Zickzack-Reihenfolge (Index 0 = Gleichanteil).
type Block = [i16; 64];

#[derive(Debug, Clone)]
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
}

/// Huffman-Tabelle zum Dekodieren (kanonisch, nach JPEG-Norm F.2.2.3).
#[derive(Clone, Default)]
struct Huff {
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn new(bits: &[u8; 16], vals: Vec<u8>) -> Huff {
        let mut h = Huff { vals, ..Default::default() };
        let mut code = 0i32;
        let mut k = 0i32;
        for l in 1..=16 {
            let n = bits[l - 1] as i32;
            if n == 0 {
                h.maxcode[l] = -1;
            } else {
                h.valptr[l] = k;
                h.mincode[l] = code;
                code += n;
                k += n;
                h.maxcode[l] = code - 1;
            }
            code <<= 1;
        }
        h.maxcode[17] = i32::MAX;
        h
    }
}

/// Liest die Bits der Huffman-Daten (mit Füll-Bytes `FF 00`). Bei einem Marker oder am Ende
/// kommen Nullen – wie bei üblichen Decodern.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    n: u32,
    /// Marker oder Dateiende erreicht: ab hier fehlen die Daten
    ended: bool,
    /// so viele der vorgelesenen Bits sind Füllnullen nach dem Ende
    pad: u32,
}

impl<'a> Bits<'a> {
    fn fill(&mut self) {
        while self.n <= 56 {
            let mut byte = 0u8;
            if !self.ended {
                match self.data.get(self.pos) {
                    None => self.ended = true,
                    Some(&0xFF) => match self.data.get(self.pos + 1) {
                        Some(0x00) => {
                            byte = 0xFF;
                            self.pos += 2;
                        }
                        Some(0xFF) => {
                            // Füll-FF vor einem Marker
                            self.pos += 1;
                            continue;
                        }
                        _ => self.ended = true,
                    },
                    Some(&b) => {
                        byte = b;
                        self.pos += 1;
                    }
                }
            }
            self.acc |= (byte as u64) << (56 - self.n);
            self.n += 8;
            if self.ended {
                self.pad += 8;
            }
        }
    }

    fn bit(&mut self) -> i32 {
        if self.n == 0 {
            self.fill();
        }
        let b = (self.acc >> 63) as i32;
        self.acc <<= 1;
        self.n -= 1;
        self.pad = self.pad.min(self.n);
        b
    }

    fn bits(&mut self, count: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        if self.n < count {
            self.fill();
        }
        let v = (self.acc >> (64 - count)) as i32;
        self.acc <<= count;
        self.n -= count;
        self.pad = self.pad.min(self.n);
        v
    }

    fn decode(&mut self, h: &Huff) -> Option<u8> {
        let mut code = 0i32;
        for l in 1..=16 {
            code = (code << 1) | self.bit();
            if h.maxcode[l] >= 0 && code <= h.maxcode[l] {
                let i = (h.valptr[l] + code - h.mincode[l]) as usize;
                return h.vals.get(i).copied();
            }
        }
        None
    }

    /// Neustart-Marker: restliche Bits verwerfen, nächsten RSTn suchen und überspringen.
    fn restart(&mut self) {
        self.acc = 0;
        self.n = 0;
        self.pad = 0;
        // ab der aktuellen Leseposition den nächsten RST-Marker suchen
        let mut p = self.pos;
        while p + 1 < self.data.len() {
            if self.data[p] == 0xFF && (0xD0..=0xD7).contains(&self.data[p + 1]) {
                self.pos = p + 2;
                self.ended = false;
                return;
            }
            p += 1;
        }
    }

    /// Alle echten Bits sind verbraucht (der Rest wären Füllnullen).
    fn ended(&self) -> bool {
        self.ended && self.n <= self.pad
    }
}

fn extend(v: i32, t: u32) -> i32 {
    if t == 0 {
        0
    } else if v < (1 << (t - 1)) {
        v - (1 << t) + 1
    } else {
        v
    }
}

/// Zerlegte JPEG-Datei mit allen Koeffizienten.
#[derive(Clone)]
pub struct Jpeg {
    /// Segmente vor den Bilddaten ohne DHT/DRI: (Marker, Inhalt ohne Länge)
    pre: Vec<(u8, Vec<u8>)>,
    comps: Vec<Comp>,
    /// Quantisierung des Gleichanteils je Komponente
    q0: Vec<i32>,
    /// ganze Quantisierungstabelle je Komponente (Zickzack-Reihenfolge wie die Blöcke)
    qt: Vec<[i32; 64]>,
    hmax: usize,
    vmax: usize,
    mcux: usize,
    mcuy: usize,
    /// je MCU alle Blöcke in Datenstrom-Reihenfolge
    mcus: Vec<Vec<Block>>,
    /// so viele MCUs kamen aus echten Daten, der Rest fehlte (Datei zu kurz)
    valid: usize,
}

impl Jpeg {
    /// Liest eine Baseline-JPEG-Datei (auch beschädigt).
    pub fn parse(data: &[u8]) -> Result<Jpeg> {
        if data.get(0..2) != Some(&[0xFF, 0xD8]) {
            bail!("keine JPEG-Datei");
        }
        let mut pre = Vec::new();
        let mut qt = [[1i32; 64]; 4];
        let mut dc: [Option<Huff>; 4] = Default::default();
        let mut ac: [Option<Huff>; 4] = Default::default();
        let mut comps: Vec<Comp> = Vec::new();
        let mut restart = 0usize;
        let mut i = 2;
        loop {
            // Marker suchen (Füll-FF überspringen)
            while data.get(i) == Some(&0xFF) && data.get(i + 1) == Some(&0xFF) {
                i += 1;
            }
            if data.get(i) != Some(&0xFF) {
                bail!("Dateikopf beschädigt (kein Marker an Stelle {i})");
            }
            let marker = *data.get(i + 1).context("Dateikopf zu kurz")?;
            let len = u16::from_be_bytes([*data.get(i + 2).context("Dateikopf zu kurz")?, *data.get(i + 3).context("Dateikopf zu kurz")?]) as usize;
            let seg = data.get(i + 4..i + 2 + len).context("Segment im Dateikopf zu kurz")?;
            let next = i + 2 + len;
            match marker {
                0xDB => {
                    let mut p = 0;
                    while p < seg.len() {
                        let (pq, tq) = (seg[p] >> 4, (seg[p] & 15) as usize);
                        for k in 0..64 {
                            let q = if pq == 0 { *seg.get(p + 1 + k).context("DQT")? as i32 } else { u16::from_be_bytes([*seg.get(p + 1 + 2 * k).context("DQT")?, *seg.get(p + 2 + 2 * k).context("DQT")?]) as i32 };
                            qt[tq.min(3)][k] = q.max(1);
                        }
                        p += 1 + if pq == 0 { 64 } else { 128 };
                    }
                    pre.push((marker, seg.to_vec()));
                }
                0xC0 | 0xC1 => {
                    let nf = *seg.get(5).context("SOF")? as usize;
                    for c in 0..nf {
                        let b = seg.get(6 + c * 3..9 + c * 3).context("SOF")?;
                        comps.push(Comp { id: b[0], h: (b[1] >> 4).max(1) as usize, v: (b[1] & 15).max(1) as usize, tq: (b[2] & 3) as usize, td: 0, ta: 0 });
                    }
                    if u16::from_be_bytes([seg[1], seg[2]]) == 0 {
                        bail!("Bildhöhe steht erst am Ende der Datei (DNL) – nicht unterstützt");
                    }
                    pre.push((marker, seg.to_vec()));
                }
                0xC2 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => bail!("progressives oder verlustfreies JPEG – nur Baseline wird verlustfrei repariert"),
                0xC4 => {
                    let mut p = 0;
                    while p + 17 <= seg.len() {
                        let (tc, th) = (seg[p] >> 4, (seg[p] & 15) as usize);
                        let mut bits = [0u8; 16];
                        bits.copy_from_slice(&seg[p + 1..p + 17]);
                        let n: usize = bits.iter().map(|&b| b as usize).sum();
                        let vals = seg.get(p + 17..p + 17 + n).context("DHT")?.to_vec();
                        let h = Huff::new(&bits, vals);
                        if tc == 0 { dc[th.min(3)] = Some(h) } else { ac[th.min(3)] = Some(h) }
                        p += 17 + n;
                    }
                }
                0xDD => restart = u16::from_be_bytes([*seg.first().context("DRI")?, *seg.get(1).context("DRI")?]) as usize,
                0xDA => {
                    let ns = *seg.first().context("SOS")? as usize;
                    if comps.is_empty() {
                        bail!("Bilddaten vor dem Bildkopf");
                    }
                    if ns != comps.len() {
                        bail!("mehrere Scans – nicht unterstützt");
                    }
                    for k in 0..ns {
                        let b = seg.get(1 + k * 2..3 + k * 2).context("SOS")?;
                        let c = comps.iter_mut().find(|c| c.id == b[0]).context("SOS: unbekannte Komponente")?;
                        c.td = (b[1] >> 4) as usize & 3;
                        c.ta = (b[1] & 15) as usize & 3;
                    }
                    let sof = pre.iter().find(|(m, _)| matches!(m, 0xC0 | 0xC1)).context("kein Bildkopf")?.1.clone();
                    let height = u16::from_be_bytes([sof[1], sof[2]]) as usize;
                    let width = u16::from_be_bytes([sof[3], sof[4]]) as usize;
                    return Self::decode_scan(&data[next..], pre, comps, qt, dc, ac, restart, width, height);
                }
                0xD9 => bail!("keine Bilddaten"),
                _ => pre.push((marker, seg.to_vec())),
            }
            i = next;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_scan(scan: &[u8], pre: Vec<(u8, Vec<u8>)>, mut comps: Vec<Comp>, qt: [[i32; 64]; 4], dc: [Option<Huff>; 4], ac: [Option<Huff>; 4], restart: usize, width: usize, height: usize) -> Result<Jpeg> {
        if comps.len() == 1 {
            // ein Kanal: eine MCU = ein Block, Abtastfaktoren spielen keine Rolle
            comps[0].h = 1;
            comps[0].v = 1;
        }
        let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
        let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
        let mcux = width.div_ceil(8 * hmax);
        let mcuy = height.div_ceil(8 * vmax);
        let total = mcux * mcuy;
        if total == 0 || total > 4_000_000 {
            bail!("ungewöhnliche Bildgröße {width}×{height}");
        }
        for c in &comps {
            if dc[c.td].is_none() || ac[c.ta].is_none() {
                bail!("Huffman-Tabelle fehlt");
            }
        }
        let q0 = comps.iter().map(|c| qt[c.tq][0]).collect();
        let qt: Vec<[i32; 64]> = comps.iter().map(|c| qt[c.tq]).collect();
        let mut bits = Bits { data: scan, pos: 0, acc: 0, n: 0, ended: false, pad: 0 };
        let mut pred = vec![0i32; comps.len()];
        let mut mcus = Vec::with_capacity(total);
        let mut valid = total;
        for m in 0..total {
            if restart > 0 && m > 0 && m % restart == 0 {
                bits.restart();
                pred.iter_mut().for_each(|p| *p = 0);
            }
            if valid == total && bits.ended() {
                valid = m;
            }
            let mut blocks = Vec::with_capacity(comps.iter().map(|c| c.h * c.v).sum());
            for (ci, c) in comps.iter().enumerate() {
                let (hd, ha) = (dc[c.td].as_ref().unwrap_or_else(|| unreachable!()), ac[c.ta].as_ref().unwrap_or_else(|| unreachable!()));
                for _ in 0..c.h * c.v {
                    let mut b: Block = [0; 64];
                    let t = bits.decode(hd).unwrap_or(0) as u32;
                    let diff = if t > 11 { 0 } else { extend(bits.bits(t), t) };
                    pred[ci] += diff;
                    b[0] = pred[ci].clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                    let mut k = 1;
                    while k < 64 {
                        let Some(rs) = bits.decode(ha) else { break };
                        let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
                        if s == 0 {
                            if r == 15 {
                                k += 16;
                                continue;
                            }
                            break;
                        }
                        k += r;
                        if k > 63 {
                            break;
                        }
                        b[k] = extend(bits.bits(s), s) as i16;
                        k += 1;
                    }
                    blocks.push(b);
                }
            }
            mcus.push(blocks);
        }
        Ok(Jpeg { pre, comps, q0, qt, hmax, vmax, mcux, mcuy, mcus, valid })
    }

    /// Gleichanteile als Raster in Y-Block-Auflösung (Pixelwerte um 0, nicht begrenzt).
    fn dc_grid(&self) -> Grid {
        let (gw, gh) = (self.mcux * self.hmax, self.mcuy * self.vmax);
        let mut data = vec![[0i32; 3]; gw * gh];
        // Position jedes Blocks in der MCU
        let mut offs = Vec::new();
        for (ci, c) in self.comps.iter().enumerate() {
            for by in 0..c.v {
                for bx in 0..c.h {
                    offs.push((ci, c, bx, by));
                }
            }
        }
        for my in 0..self.mcuy {
            for mx in 0..self.mcux {
                let mcu = &self.mcus[my * self.mcux + mx];
                for (bi, &(ci, c, bx, by)) in offs.iter().enumerate() {
                    if ci > 2 {
                        continue;
                    }
                    let v = mcu[bi][0] as i32 * self.q0[ci] / 8;
                    // Block deckt (hmax/h × vmax/v) Y-Blöcke ab
                    let (sx, sy) = (self.hmax / c.h, self.vmax / c.v);
                    for dy in 0..sy {
                        for dx in 0..sx {
                            let gx = mx * self.hmax + bx * sx + dx;
                            let gy = my * self.vmax + by * sy + dy;
                            data[gy * gw + gx][ci] = v;
                        }
                    }
                }
            }
        }
        if self.comps.len() == 1 {
            for p in &mut data {
                p[1] = 0;
                p[2] = 0;
            }
        }
        Grid { w: gw as u32, h: gh as u32, data, clamp: false }
    }

    /// Eine im Raster gefundene Bruchstelle auf die MCUs anwenden.
    fn apply(&mut self, d: &Damage) {
        let (hmax, vmax) = (self.hmax as i64, self.vmax as i64);
        let row = d.row as i64 / vmax;
        let col = d.col as i64 / hmax;
        let k = (d.shift as f64 / hmax as f64).round() as i64;
        let start = (row * self.mcux as i64 + col).max(0) as usize;
        let dc_off: Vec<i32> = (0..self.comps.len()).map(|ci| if ci < 3 { ((d.offset[ci] * 8) as f64 / self.q0[ci] as f64).round() as i32 } else { 0 }).collect();
        let old = self.mcus.clone();
        let total = old.len();
        for j in start..total {
            let src = j as i64 - k;
            let ok = src >= start as i64 && (src as usize) < total && (src as usize) < self.valid;
            if ok {
                let mut m = old[src as usize].clone();
                let mut bi = 0;
                for (ci, c) in self.comps.iter().enumerate() {
                    for _ in 0..c.h * c.v {
                        m[bi][0] = (m[bi][0] as i32 - dc_off[ci]).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        bi += 1;
                    }
                }
                self.mcus[j] = m;
            } else if j >= self.mcux {
                // verloren: MCU darüber übernehmen
                self.mcus[j] = self.mcus[j - self.mcux].clone();
            }
        }
        // nach dem Verschieben stammen die MCUs bis `valid + k` aus echten Daten
        self.valid = (self.valid as i64 + k).clamp(0, total as i64) as usize;
        self.clean_garbage(start);
    }

    /// Datenmüll an der Bruchstelle: Bis der Decoder wieder im Takt ist, liest er ein paar
    /// Blöcke falsch, dazu kommen die wirklich fehlenden – zusammen ein schmaler Streifen in
    /// der Blockzeile des Bruchs. Der Rest dieser Blockzeile wird deshalb immer aus der Zeile
    /// darüber und darunter überblendet (Mittel der Koeffizienten = Mittel der Pixel). In der
    /// Blockzeile davor und danach werden nur MCUs ersetzt, die nicht zwischen oben und unten
    /// passen (`is_garbage`).
    fn clean_garbage(&mut self, start: usize) {
        let w = self.mcux;
        let total = self.mcus.len();
        let row_end = ((start / w + 1) * w).min(total);
        for j in start..row_end {
            if j >= w && j + w < total {
                self.mcus[j] = self.interpolate(j);
            }
        }
        // Davor: der Decoder hat schon vor der erkannten Stelle Müll gelesen (Datenverlust
        // liegt früher, als die Bilder wieder zusammenpassen). Eine Bildbreite zurück jede
        // MCU einzeln prüfen; der Müll hat Lücken, deshalb nicht beim ersten Treffer aufhören.
        for j in start.saturating_sub(w).max(w)..start {
            if j + w < total && self.is_garbage(j) {
                self.mcus[j] = self.interpolate(j);
            }
        }
        // in der nächsten Blockzeile nur einzelne Ausreißer
        for j in row_end..(row_end + w).min(total) {
            if j >= w && j + w < total && self.is_garbage(j) {
                self.mcus[j] = self.interpolate(j);
            }
        }
    }

    /// Ersatz für die MCU `j`: je Komponente ein senkrechter Verlauf von der untersten
    /// Pixelzeile der MCU darüber zur obersten der MCU darunter. Ein bloßes Mitteln der
    /// Koeffizienten legte beide Muster übereinander (Streifen, Mischfarben wie Rosa aus Rot
    /// und Weiß). Gerechnet wird in den DCT-Koeffizienten: jede Spaltenfrequenz `u` der
    /// Randzeilen wird über die Höhe linear verlaufen lassen.
    fn interpolate(&self, j: usize) -> Vec<Block> {
        let w = self.mcux;
        let (above, below) = (&self.mcus[j - w], &self.mcus[j + w]);
        let mut out = self.mcus[j].clone();
        // orthonormale 1-D-DCT-Basis: c(v, y)
        let c = |v: usize, y: usize| {
            let a = if v == 0 { (1.0f64 / 8.0).sqrt() } else { (2.0f64 / 8.0).sqrt() };
            a * (((2 * y + 1) * v) as f64 * std::f64::consts::PI / 16.0).cos()
        };
        let mut first = 0;
        for (ci, comp) in self.comps.iter().enumerate() {
            let q = &self.qt[ci];
            let (h, vn) = (comp.h, comp.v);
            // Block-Koeffizienten in natürlicher Lage, entquantisiert: f[v * 8 + u]
            let deq = |b: &Block| -> [f64; 64] {
                let mut f = [0.0; 64];
                for k in 0..64 {
                    f[ZIGZAG[k]] = b[k] as f64 * q[k] as f64;
                }
                f
            };
            for bx in 0..h {
                // Randzeilen als Spaltenfrequenzen: unten im untersten Block darüber, oben im
                // obersten Block darunter
                let fa = deq(&above[first + (vn - 1) * h + bx]);
                let fc = deq(&below[first + bx]);
                let mut ra = [0.0f64; 8];
                let mut rc = [0.0f64; 8];
                for u in 0..8 {
                    for v in 0..8 {
                        ra[u] += fa[v * 8 + u] * c(v, 7);
                        rc[u] += fc[v * 8 + u] * c(v, 0);
                    }
                }
                let rows = (vn * 8) as f64;
                for by in 0..vn {
                    // Gewichte je Zeilenfrequenz für den Verlauf in diesem Block
                    let mut w0 = [0.0f64; 8];
                    let mut w1 = [0.0f64; 8];
                    for v in 0..8 {
                        for y in 0..8 {
                            let t = ((by * 8 + y) as f64 + 1.0) / (rows + 1.0);
                            w0[v] += (1.0 - t) * c(v, y);
                            w1[v] += t * c(v, y);
                        }
                    }
                    let blk = &mut out[first + by * h + bx];
                    for k in 0..64 {
                        let (v, u) = (ZIGZAG[k] / 8, ZIGZAG[k] % 8);
                        let g = ra[u] * w0[v] + rc[u] * w1[v];
                        blk[k] = (g / q[k] as f64).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                    }
                }
            }
            first += h * vn;
        }
        out
    }

    /// Passt eine MCU nicht zwischen die MCU darüber und darunter? Jeder Block einzeln
    /// (ein einzelner kaputter Block, z. B. nur im Farbanteil, fällt im Mittel der MCU nicht
    /// auf), Gleichanteil (Farbe, in Pixelstufen) und Wechselanteile (Muster) getrennt, jeweils
    /// gegen den Abstand oben–unten: in unruhigen Gegenden darf mehr abweichen.
    fn is_garbage(&self, j: usize) -> bool {
        let w = self.mcux;
        let (a, m, c) = (&self.mcus[j - w], &self.mcus[j], &self.mcus[j + w]);
        let mut bi = 0;
        for (ci, comp) in self.comps.iter().enumerate() {
            let q = self.q0[ci.min(2)] as i64;
            for _ in 0..comp.h * comp.v {
                let (x, y, z) = (&a[bi], &m[bi], &c[bi]);
                bi += 1;
                // Gleichanteil: schon wenige Stufen fallen als Fleck auf; natürliche Übergänge
                // haben oben und unten einen ähnlich großen Abstand
                let mid = (x[0] as i64 + z[0] as i64) / 2;
                let d_off = ((y[0] as i64 - mid) * q / 8).abs();
                let d_spread = (x[0] as i64 - z[0] as i64).abs() * q / 8;
                if d_off > 3 && d_off > d_spread + 2 {
                    return true;
                }
                // Muster: ein Block, der wirklich dazwischen liegt, weicht höchstens um den
                // halben Abstand ab
                let (mut off, mut spread) = (0i64, 0i64);
                for i in 1..64 {
                    let mid = (x[i] as i64 + z[i] as i64) / 2;
                    off += (y[i] as i64 - mid).abs();
                    spread += (x[i] as i64 - z[i] as i64).abs();
                }
                if off > spread * 3 / 4 + 30 {
                    return true;
                }
            }
        }
        false
    }

    /// Schreibt die Datei neu: alle Segmente wie vorher, neue Huffman-Tabellen, keine
    /// Neustart-Marker.
    pub fn write(&self) -> Vec<u8> {
        // Statistik je Tabelle
        let mut dc_freq = [[0u32; 257]; 4];
        let mut ac_freq = [[0u32; 257]; 4];
        self.walk(|_, ci, kind, sym, _, _| {
            let c = &self.comps[ci];
            if kind == 0 {
                dc_freq[c.td][sym as usize] += 1;
            } else {
                ac_freq[c.ta][sym as usize] += 1;
            }
        });
        let used_dc: Vec<usize> = (0..4).filter(|&t| self.comps.iter().any(|c| c.td == t)).collect();
        let used_ac: Vec<usize> = (0..4).filter(|&t| self.comps.iter().any(|c| c.ta == t)).collect();
        let mut dc_codes = vec![[(0u16, 0u8); 256]; 4];
        let mut ac_codes = vec![[(0u16, 0u8); 256]; 4];
        let mut dht = Vec::new();
        for (class, used, freq, codes) in [(0u8, &used_dc, &mut dc_freq, &mut dc_codes), (1u8, &used_ac, &mut ac_freq, &mut ac_codes)] {
            for &t in used.iter() {
                let (bits, vals) = optimal_table(&freq[t]);
                codes[t] = code_table(&bits, &vals);
                dht.push(class << 4 | t as u8);
                dht.extend_from_slice(&bits);
                dht.extend_from_slice(&vals);
            }
        }
        let mut out = vec![0xFF, 0xD8];
        let seg = |out: &mut Vec<u8>, m: u8, p: &[u8]| {
            out.extend_from_slice(&[0xFF, m]);
            out.extend_from_slice(&((p.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(p);
        };
        for (m, p) in &self.pre {
            seg(&mut out, *m, p);
        }
        seg(&mut out, 0xC4, &dht);
        let mut sos = vec![self.comps.len() as u8];
        for c in &self.comps {
            sos.push(c.id);
            sos.push((c.td as u8) << 4 | c.ta as u8);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        seg(&mut out, 0xDA, &sos);
        let mut w = BitWriter { out, acc: 0, n: 0 };
        self.walk(|_, ci, kind, sym, extra, extra_len| {
            let c = &self.comps[ci];
            let (code, len) = if kind == 0 { dc_codes[c.td][sym as usize] } else { ac_codes[c.ta][sym as usize] };
            w.put(code as u32, len as u32);
            if extra_len > 0 {
                w.put(extra, extra_len);
            }
        });
        let mut out = w.finish();
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// Geht alle Symbole des Datenstroms durch: (MCU, Komponente, 0 = DC / 1 = AC, Symbol,
    /// Zusatzbits, deren Anzahl).
    fn walk(&self, mut f: impl FnMut(usize, usize, u8, u8, u32, u32)) {
        let mut pred = vec![0i32; self.comps.len()];
        for (m, mcu) in self.mcus.iter().enumerate() {
            let mut bi = 0;
            for (ci, c) in self.comps.iter().enumerate() {
                for _ in 0..c.h * c.v {
                    let b = &mcu[bi];
                    bi += 1;
                    let diff = b[0] as i32 - pred[ci];
                    pred[ci] = b[0] as i32;
                    let (cat, extra) = magnitude(diff);
                    f(m, ci, 0, cat as u8, extra, cat);
                    let mut run = 0u32;
                    for &v in &b[1..] {
                        if v == 0 {
                            run += 1;
                            continue;
                        }
                        while run > 15 {
                            f(m, ci, 1, 0xF0, 0, 0);
                            run -= 16;
                        }
                        let (cat, extra) = magnitude(v as i32);
                        f(m, ci, 1, (run << 4 | cat) as u8, extra, cat);
                        run = 0;
                    }
                    if run > 0 {
                        f(m, ci, 1, 0x00, 0, 0);
                    }
                }
            }
        }
    }
}

/// Kategorie (Anzahl Bits) und Zusatzbits eines Werts.
fn magnitude(v: i32) -> (u32, u32) {
    if v == 0 {
        return (0, 0);
    }
    let a = v.unsigned_abs();
    let cat = 32 - a.leading_zeros();
    let extra = if v < 0 { (v - 1) as u32 & ((1 << cat) - 1) } else { v as u32 };
    (cat, extra)
}

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl BitWriter {
    fn put(&mut self, bits: u32, len: u32) {
        for i in (0..len).rev() {
            self.acc = (self.acc << 1) | ((bits >> i) & 1);
            self.n += 1;
            if self.n == 8 {
                let b = self.acc as u8;
                self.out.push(b);
                if b == 0xFF {
                    self.out.push(0);
                }
                self.acc = 0;
                self.n = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            // mit Einsen auffüllen
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
        self.out
    }
}

/// Optimale Huffman-Tabelle aus Häufigkeiten (JPEG-Norm K.2, höchstens 16 Bit lang).
fn optimal_table(freq_in: &[u32; 257]) -> ([u8; 16], Vec<u8>) {
    let mut freq: Vec<i64> = freq_in.iter().map(|&f| f as i64).collect();
    freq[256] = 1; // reserviert: kein Code aus lauter Einsen
    let mut codesize = [0usize; 257];
    let mut others = [-1i32; 257];
    loop {
        // kleinste und zweitkleinste Häufigkeit > 0
        let (mut c1, mut c2) = (-1i32, -1i32);
        let mut v = i64::MAX;
        for i in 0..257 {
            if freq[i] > 0 && freq[i] <= v {
                v = freq[i];
                c1 = i as i32;
            }
        }
        v = i64::MAX;
        for i in 0..257 {
            if freq[i] > 0 && freq[i] <= v && i as i32 != c1 {
                v = freq[i];
                c2 = i as i32;
            }
        }
        if c2 < 0 {
            break;
        }
        let (a, b) = (c1 as usize, c2 as usize);
        freq[a] += freq[b];
        freq[b] = 0;
        let mut x = a;
        codesize[x] += 1;
        while others[x] >= 0 {
            x = others[x] as usize;
            codesize[x] += 1;
        }
        others[x] = b as i32;
        let mut x = b;
        codesize[x] += 1;
        while others[x] >= 0 {
            x = others[x] as usize;
            codesize[x] += 1;
        }
    }
    let mut bits = [0i32; 33];
    for &s in codesize.iter() {
        if s > 0 {
            bits[s.min(32)] += 1;
        }
    }
    // auf 16 Bit begrenzen
    let mut i = 32;
    while i > 16 {
        while bits[i] > 0 {
            let mut j = i - 2;
            while bits[j] == 0 {
                j -= 1;
            }
            bits[i] -= 2;
            bits[i - 1] += 1;
            bits[j + 1] += 2;
            bits[j] -= 1;
        }
        i -= 1;
    }
    // reservierten Code entfernen
    let mut i = 16;
    while bits[i] == 0 {
        i -= 1;
    }
    bits[i] -= 1;
    let mut out_bits = [0u8; 16];
    for l in 1..=16 {
        out_bits[l - 1] = bits[l] as u8;
    }
    let mut vals = Vec::new();
    for size in 1..=32 {
        for (sym, &s) in codesize.iter().enumerate().take(256) {
            if s == size {
                vals.push(sym as u8);
            }
        }
    }
    (out_bits, vals)
}

/// Code und Länge je Symbol aus einer kanonischen Tabelle.
fn code_table(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut t = [(0u16, 0u8); 256];
    let mut code = 0u32;
    let mut k = 0;
    for l in 1..=16 {
        for _ in 0..bits[l - 1] {
            if let Some(&v) = vals.get(k) {
                t[v as usize] = (code as u16, l as u8);
            }
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    t
}

/// Ergebnis der verlustfreien Reparatur.
pub struct Fixed {
    /// neue Datei
    pub bytes: Vec<u8>,
    /// gefundene Bruchstellen (im Raster der Blöcke)
    pub found: Vec<Damage>,
}

/// Sucht und behebt Bruchstellen in einer Baseline-JPEG-Datei. `Ok(None)`: nichts gefunden.
pub fn repair_jpeg(data: &[u8]) -> Result<Option<Fixed>> {
    let jpeg = Jpeg::parse(data)?;
    let found = jpeg.detect_all();
    if found.is_empty() {
        return Ok(None);
    }
    Ok(Some(Fixed { bytes: jpeg.with_breaks(&found), found }))
}

impl Jpeg {
    /// Raster der Reparatur: (Höhe einer Blockzeile, Breite einer MCU) in 8×8-Blöcken.
    pub(crate) fn steps(&self) -> (u32, u32) {
        (self.vmax as u32, self.hmax as u32)
    }

    /// Größe des Block-Rasters (Breite, Höhe in 8×8-Blöcken).
    pub(crate) fn grid_size(&self) -> (u32, u32) {
        ((self.mcux * self.hmax) as u32, (self.mcuy * self.vmax) as u32)
    }

    /// Alle Bruchstellen suchen (in der Reihenfolge, in der sie behoben werden müssen).
    pub(crate) fn detect_all(&self) -> Vec<Damage> {
        let mut jpeg = self.clone();
        let opts = Opts { band: Some(jpeg.vmax as u32), exact: true, unit: jpeg.hmax as u32 };
        let mut found = Vec::new();
        while found.len() < 8 {
            let grid = jpeg.dc_grid();
            // weiter oben kann noch ein schwächerer Bruch liegen: immer wieder von oben suchen
            let Some(d) = crate::repair::detect(&grid, 1, opts) else { break };
            jpeg.apply(&d);
            found.push(d);
        }
        found
    }

    /// Neue Datei mit den Bruchstellen `breaks` (nacheinander) behoben.
    pub(crate) fn with_breaks(&self, breaks: &[Damage]) -> Vec<u8> {
        let mut jpeg = self.clone();
        for d in breaks {
            jpeg.apply(d);
        }
        jpeg.write()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbImage};

    fn scene(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let hsh = (x / 5).wrapping_mul(2_654_435_761) >> 27;
            let stripes = hsh as f32 * (1.0 + (y as f32 * 0.02).sin());
            let wave = ((x as f32 * 0.07).sin() * 40.0) + ((x as f32 * 0.013 + fy * 3.0).cos() * 25.0);
            image::Rgb([
                (60.0 + fx * 120.0 + stripes + wave).clamp(0.0, 255.0) as u8,
                (90.0 + fy * 80.0 + wave * 0.5).clamp(0.0, 255.0) as u8,
                (140.0 - fx * 60.0 + stripes * 0.5).clamp(0.0, 255.0) as u8,
            ])
        })
    }

    fn encode(img: &RgbImage) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img.clone()).write_to(&mut buf, image::ImageFormat::Jpeg).unwrap();
        buf.into_inner()
    }

    /// Ersetzte MCU in einem senkrechten Verlauf mit Muster: Der Verlauf trifft die Farbe
    /// fast genau, und es entsteht keine Mischfarbe aus Ober- und Unterkante.
    #[test]
    fn interpolated_mcu_follows_vertical_gradient() {
        // oben rot, unten weiß, mit senkrechten Streifen (Muster in x)
        let img = RgbImage::from_fn(128, 128, |x, y| {
            let t = y as f32 / 127.0;
            let s = if (x / 4) % 2 == 0 { 0.0 } else { 20.0 };
            image::Rgb([(200.0 + 55.0 * t - s).clamp(0.0, 255.0) as u8, (40.0 + 215.0 * t - s).clamp(0.0, 255.0) as u8, (40.0 + 215.0 * t - s).clamp(0.0, 255.0) as u8])
        });
        let data = encode(&img);
        let mut j = Jpeg::parse(&data).unwrap();
        let orig = image::load_from_memory(&data).unwrap().to_rgb8();
        let k = j.mcux * (j.mcuy / 2) + j.mcux / 2;
        j.mcus[k] = j.interpolate(k);
        let out = image::load_from_memory(&j.write()).unwrap().to_rgb8();
        let (mw, mh) = (8 * j.hmax as u32, 8 * j.vmax as u32);
        let (x0, y0) = ((k % j.mcux) as u32 * mw, (k / j.mcux) as u32 * mh);
        let e = diff(&image::imageops::crop_imm(&orig, x0, y0, mw, mh).to_image(), &image::imageops::crop_imm(&out, x0, y0, mw, mh).to_image());
        assert!(e < 12.0, "Abweichung {e:.1}");
    }

    fn diff(a: &RgbImage, b: &RgbImage) -> f64 {
        let s: i64 = a.as_raw().iter().zip(b.as_raw()).map(|(x, y)| (*x as i64 - *y as i64).abs()).sum();
        s as f64 / a.as_raw().len() as f64
    }

    #[test]
    fn roundtrip_is_lossless() {
        let data = encode(&scene(200, 120));
        let j = Jpeg::parse(&data).unwrap();
        assert_eq!(j.valid, j.mcus.len());
        let out = j.write();
        let a = image::load_from_memory(&data).unwrap().to_rgb8();
        let b = image::load_from_memory(&out).unwrap().to_rgb8();
        assert_eq!(a.as_raw(), b.as_raw(), "Neu geschriebene Datei weicht ab");
        // Zickzack-Tabelle ist eine Permutation
        let mut z = ZIGZAG.to_vec();
        z.sort_unstable();
        assert_eq!(z, (0..64).collect::<Vec<_>>());
    }

    #[test]
    fn repairs_damaged_mcus_losslessly() {
        let orig = scene(320, 240);
        let data = encode(&orig);
        let mut j = Jpeg::parse(&data).unwrap();
        let clean: Vec<u8> = j.write();
        // Schaden nachbauen: ab MCU-Zeile 5 fehlen 3 MCUs, Gleichanteil verschoben
        let start = 5 * j.mcux;
        let k = 3;
        let old = j.mcus.clone();
        for m in start..old.len() {
            let mut blk = if m + k < old.len() { old[m + k].clone() } else { old[old.len() - 1].clone() };
            let mut bi = 0;
            for (ci, c) in j.comps.iter().enumerate() {
                for _ in 0..c.h * c.v {
                    blk[bi][0] += [-40, 10, -15][ci];
                    bi += 1;
                }
            }
            j.mcus[m] = blk;
        }
        j.valid = old.len() - k;
        let broken = j.write();
        let (fixed, found) = {
            let f = repair_jpeg(&broken).unwrap().expect("Bruch gefunden");
            (f.bytes, f.found)
        };
        assert_eq!(found.len(), 1, "{found:?}");
        let d = found[0];
        let hmax = j.hmax as i32;
        // die ersten k MCUs nach dem Bruch fehlen wirklich: Bruchspalte irgendwo davor
        assert_eq!((d.row as usize / j.vmax, d.shift / hmax), (5, 3), "{d:?}");
        assert!(d.col as i32 <= 3 * hmax, "{d:?}");
        let a = image::load_from_memory(&clean).unwrap().to_rgb8();
        let b = image::load_from_memory(&broken).unwrap().to_rgb8();
        let c = image::load_from_memory(&fixed).unwrap().to_rgb8();
        let rows = (5 * 8 * j.vmax) as u32..(240 - 2 * 8 * j.vmax as u32);
        let crop = |i: &RgbImage| image::imageops::crop_imm(i, 0, rows.start, 320, rows.end - rows.start).to_image();
        let (before, after) = (diff(&crop(&a), &crop(&b)), diff(&crop(&a), &crop(&c)));
        assert!(before > 10.0 && after < 2.0, "vorher {before:.2}, nachher {after:.2}");
    }

    /// Echte Beschädigung: mitten in den Bilddaten fehlen ein paar Bytes.
    #[test]
    fn repairs_missing_bytes() {
        let orig = scene(640, 480);
        let data = encode(&orig);
        let clean = image::load_from_memory(&data).unwrap().to_rgb8();
        // Beginn der Bilddaten suchen (nach dem SOS-Segment)
        let sos = data.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let len = u16::from_be_bytes([data[sos + 2], data[sos + 3]]) as usize;
        let scan = sos + 2 + len;
        let cut = scan + (data.len() - scan) * 2 / 5;
        let mut broken = data[..cut].to_vec();
        broken.extend_from_slice(&data[cut + 7..]);
        let j = Jpeg::parse(&broken).unwrap();
        assert!(j.valid < j.mcus.len(), "Daten sollten am Ende fehlen");
        let f = repair_jpeg(&broken).unwrap().expect("Bruch gefunden");
        eprintln!("{:?}", f.found);
        let fixed = image::load_from_memory(&f.bytes).unwrap().to_rgb8();
        let bad = Jpeg::parse(&broken).unwrap().write();
        let bad = image::load_from_memory(&bad).unwrap().to_rgb8();
        // untere Hälfte (unter dem Bruch, ohne die letzten fehlenden Zeilen) vergleichen
        let crop = |i: &RgbImage| image::imageops::crop_imm(i, 0, 300, 640, 140).to_image();
        let (before, after) = (diff(&crop(&clean), &crop(&bad)), diff(&crop(&clean), &crop(&fixed)));
        assert!(before > 10.0 && after < 3.0, "vorher {before:.2}, nachher {after:.2}");
    }

    #[test]
    fn intact_file_is_left_alone() {
        let data = encode(&scene(320, 240));
        assert!(repair_jpeg(&data).unwrap().is_none());
    }

    #[test]
    fn rejects_non_jpeg() {
        assert!(Jpeg::parse(b"kein jpeg").is_err());
    }
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    /// Ordner durchsuchen: `FOTOEDIT_SCAN=<ordner>` (nur von Hand); schreibt Reparaturen nach `<ordner>\fixed`.
    #[test]
    #[ignore]
    fn scan_folder() {
        let Ok(dir) = std::env::var("FOTOEDIT_SCAN") else { return };
        let out = std::path::Path::new(&dir).join("fixed");
        let _ = std::fs::create_dir_all(&out);
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            let data = if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")) {
                std::fs::read(&p).unwrap()
            } else if matches!(fotocore::group::kind_of(&p), Some(fotocore::group::Kind::Raw)) {
                // RAW: das eingebettete JPEG
                match fotocore::preview::source_jpeg(&p) {
                    Ok(Some(b)) => b,
                    _ => continue,
                }
            } else {
                continue;
            };
            let mut name = p.file_name().unwrap().to_string_lossy().to_string();
            if !name.to_lowercase().ends_with(".jpg") {
                name += ".jpg";
            }
            let j = match Jpeg::parse(&data) {
                Ok(j) => j,
                Err(e) => {
                    eprintln!("{name}: {e:#}");
                    continue;
                }
            };
            let short = j.valid < j.mcus.len();
            match repair_jpeg(&data) {
                Ok(Some(f)) => {
                    eprintln!("{name}: {} Bruch/Brüche {:?} (Daten zu kurz: {short})", f.found.len(), f.found);
                    // Vorher/Nachher verkleinert nebeneinander
                    let a = image::load_from_memory(&data).map(|i| i.thumbnail(700, 700).to_rgb8());
                    let b = image::load_from_memory(&f.bytes).map(|i| i.thumbnail(700, 700).to_rgb8());
                    if let (Ok(a), Ok(b)) = (a, b) {
                        let mut c = image::RgbImage::new(a.width() + b.width() + 10, a.height().max(b.height()));
                        image::imageops::replace(&mut c, &a, 0, 0);
                        image::imageops::replace(&mut c, &b, (a.width() + 10) as i64, 0);
                        c.save(out.join(format!("cmp_{name}"))).unwrap();
                    }
                    // Ausschnitt in voller Größe um jede Bruchstelle
                    if let Ok(full) = image::load_from_memory(&f.bytes) {
                        let full = full.to_rgb8();
                        for (i, d) in f.found.iter().enumerate() {
                            let y = (d.row * 8).saturating_sub(48).min(full.height().saturating_sub(96));
                            let x = (d.col * 8).saturating_sub(300).min(full.width().saturating_sub(600));
                            let c = image::imageops::crop_imm(&full, x, y, 600, 96).to_image();
                            c.save(out.join(format!("seam{i}_{name}"))).unwrap();
                        }
                    }
                    std::fs::write(out.join(&name), f.bytes).unwrap();
                }
                Ok(None) if short => eprintln!("{name}: Daten zu kurz, aber kein Bruch erkannt"),
                Ok(None) => {}
                Err(e) => eprintln!("{name}: {e:#}"),
            }
        }
    }
}
