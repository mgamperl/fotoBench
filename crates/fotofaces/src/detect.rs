//! YuNet-Ausgaben auswerten (ankerfrei, Schrittweiten 8/16/32) und Überlappungen
//! entfernen – rein, ohne ONNX Runtime.

/// Ein gefundenes Gesicht in Pixeln des Eingabebildes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawFace {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
    /// Rechtes Auge, linkes Auge, Nase, rechter und linker Mundwinkel (aus Sicht der Person)
    pub kps: [(f32, f32); 5],
}

impl RawFace {
    pub fn iou(&self, o: &RawFace) -> f32 {
        let ix = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let iy = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        if ix <= 0.0 || iy <= 0.0 {
            return 0.0;
        }
        let inter = ix * iy;
        inter / (self.w * self.h + o.w * o.h - inter)
    }
    /// Verschieben und skalieren: `(v + off) / scale`.
    pub fn map(&self, off: (f32, f32), scale: f32) -> RawFace {
        let p = |(x, y): (f32, f32)| ((x + off.0) / scale, (y + off.1) / scale);
        let (x, y) = p((self.x, self.y));
        RawFace { x, y, w: self.w / scale, h: self.h / scale, score: self.score, kps: self.kps.map(p) }
    }
}

/// Ausgaben einer Schrittweite: cls, obj (je n), bbox (4n), kps (10n).
pub struct StrideOut<'a> {
    pub stride: usize,
    pub cls: &'a [f32],
    pub obj: &'a [f32],
    pub bbox: &'a [f32],
    pub kps: &'a [f32],
}

/// Dekodiert die Ausgaben für ein Eingabebild der Größe `size`×`size`.
pub fn decode(outs: &[StrideOut], size: usize, threshold: f32) -> Vec<RawFace> {
    let mut v = Vec::new();
    for o in outs {
        let cols = size / o.stride;
        let n = cols * cols;
        let s = o.stride as f32;
        for i in 0..n.min(o.cls.len()).min(o.obj.len()) {
            let score = (o.cls[i].clamp(0.0, 1.0) * o.obj[i].clamp(0.0, 1.0)).sqrt();
            if score < threshold {
                continue;
            }
            let (r, c) = ((i / cols) as f32, (i % cols) as f32);
            let b = &o.bbox[i * 4..i * 4 + 4];
            let cx = (c + b[0]) * s;
            let cy = (r + b[1]) * s;
            let w = b[2].exp() * s;
            let h = b[3].exp() * s;
            let k = &o.kps[i * 10..i * 10 + 10];
            let mut kps = [(0.0, 0.0); 5];
            for (j, kp) in kps.iter_mut().enumerate() {
                *kp = ((k[2 * j] + c) * s, (k[2 * j + 1] + r) * s);
            }
            v.push(RawFace { x: cx - w / 2.0, y: cy - h / 2.0, w, h, score, kps });
        }
    }
    v
}

/// Nicht-Maximum-Unterdrückung: beste zuerst, Überlappende (IoU > `iou`) fallen weg.
pub fn nms(mut v: Vec<RawFace>, iou: f32) -> Vec<RawFace> {
    v.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut keep: Vec<RawFace> = Vec::new();
    for f in v {
        // auch „Gesicht in Gesicht“ (kleiner Rahmen fast ganz im größeren) verwerfen
        let inside = |k: &RawFace| {
            let ix = (f.x + f.w).min(k.x + k.w) - f.x.max(k.x);
            let iy = (f.y + f.h).min(k.y + k.h) - f.y.max(k.y);
            ix > 0.0 && iy > 0.0 && ix * iy > 0.8 * (f.w * f.h).min(k.w * k.h)
        };
        if keep.iter().all(|k| k.iou(&f) <= iou && !inside(k)) {
            keep.push(f);
        }
    }
    keep
}

/// Kacheln (links oben) für ein Bild `w`×`h`, Kachelgröße `tile`, Überlappung ≥ `overlap`.
pub fn tiles(w: usize, h: usize, tile: usize, overlap: usize) -> Vec<(usize, usize)> {
    let starts = |len: usize| -> Vec<usize> {
        if len <= tile {
            return vec![0];
        }
        let step = tile - overlap;
        let mut v: Vec<usize> = (0..).map(|i| i * step).take_while(|&s| s + tile < len).collect();
        v.push(len - tile);
        v
    };
    let xs = starts(w);
    let ys = starts(h);
    ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_one_face() {
        // 32×32-Eingabe, Schrittweite 16 → 2×2 Zellen; Treffer in Zelle (r=1, c=0)
        let cls = [0.0, 0.0, 0.81, 0.0];
        let obj = [0.0, 0.0, 1.0, 0.0];
        let mut bbox = [0.0f32; 16];
        bbox[8..12].copy_from_slice(&[0.5, 0.5, 0.0, (2.0f32).ln()]);
        let mut kps = [0.0f32; 40];
        kps[20..30].copy_from_slice(&[0.25, 0.25, 0.75, 0.25, 0.5, 0.5, 0.3, 0.75, 0.7, 0.75]);
        let out = decode(&[StrideOut { stride: 16, cls: &cls, obj: &obj, bbox: &bbox, kps: &kps }], 32, 0.5);
        assert_eq!(out.len(), 1);
        let f = out[0];
        assert!((f.score - 0.9).abs() < 1e-6);
        assert_eq!((f.x, f.y, f.w, f.h), (0.0, 8.0, 16.0, 32.0));
        assert_eq!(f.kps[0], (4.0, 20.0));
        let m = f.map((10.0, 0.0), 2.0);
        assert_eq!((m.x, m.y, m.w), (5.0, 4.0, 8.0));
    }

    #[test]
    fn nms_and_tiles() {
        let f = |x: f32, s: f32| RawFace { x, y: 0.0, w: 10.0, h: 10.0, score: s, kps: [(0.0, 0.0); 5] };
        let k = nms(vec![f(0.0, 0.8), f(1.0, 0.9), f(30.0, 0.7)], 0.3);
        assert_eq!(k.len(), 2);
        assert_eq!(k[0].x, 1.0);
        assert_eq!(tiles(1280, 853, 640, 160), vec![(0, 0), (480, 0), (640, 0), (0, 213), (480, 213), (640, 213)]);
        assert_eq!(tiles(500, 400, 640, 160), vec![(0, 0)]);
    }
}
