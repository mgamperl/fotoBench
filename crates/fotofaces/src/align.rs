//! Gesichtsausrichtung für SFace/ArcFace: Ähnlichkeitstransformation der fünf
//! Merkmalspunkte auf die Standardpositionen im 112×112-Bild, dann bilinear abtasten.

use image::RgbImage;

/// Zielpositionen (ArcFace-Vorlage, wie OpenCV `FaceRecognizerSF::alignCrop`).
pub const TEMPLATE: [(f32, f32); 5] = [(38.2946, 51.6963), (73.5318, 51.5014), (56.0252, 71.7366), (41.5493, 92.3655), (70.7299, 92.2041)];

pub const SIZE: u32 = 112;

/// Ähnlichkeitstransformation `q = [[a, −b], [b, a]]·p + t` (kleinste Quadrate).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Similarity {
    pub a: f32,
    pub b: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Similarity {
    pub fn estimate(src: &[(f32, f32)], dst: &[(f32, f32)]) -> Option<Similarity> {
        let n = src.len().min(dst.len());
        if n < 2 {
            return None;
        }
        let nf = n as f32;
        let (msx, msy) = src[..n].iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 / nf, a.1 + p.1 / nf));
        let (mdx, mdy) = dst[..n].iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 / nf, a.1 + p.1 / nf));
        let (mut var, mut sa, mut sb) = (0.0f32, 0.0f32, 0.0f32);
        for i in 0..n {
            let (px, py) = (src[i].0 - msx, src[i].1 - msy);
            let (qx, qy) = (dst[i].0 - mdx, dst[i].1 - mdy);
            var += px * px + py * py;
            sa += qx * px + qy * py;
            sb += qy * px - qx * py;
        }
        if var <= 1e-6 {
            return None;
        }
        let (a, b) = (sa / var, sb / var);
        Some(Similarity { a, b, tx: mdx - (a * msx - b * msy), ty: mdy - (b * msx + a * msy) })
    }
    pub fn apply(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.a * x - self.b * y + self.tx, self.b * x + self.a * y + self.ty)
    }
    pub fn inverse(&self) -> Similarity {
        let d = self.a * self.a + self.b * self.b;
        let (a, b) = (self.a / d, -self.b / d);
        Similarity { a, b, tx: -(a * self.tx - b * self.ty), ty: -(b * self.tx + a * self.ty) }
    }
}

/// Ausgerichteter 112×112-Ausschnitt.
pub fn align(img: &RgbImage, kps: &[(f32, f32); 5]) -> Option<RgbImage> {
    let m = Similarity::estimate(kps, &TEMPLATE)?;
    let inv = m.inverse();
    let (w, h) = (img.width() as i64, img.height() as i64);
    let px = |x: i64, y: i64| -> [f32; 3] {
        let p = img.get_pixel(x.clamp(0, w - 1) as u32, y.clamp(0, h - 1) as u32).0;
        [p[0] as f32, p[1] as f32, p[2] as f32]
    };
    let mut out = RgbImage::new(SIZE, SIZE);
    for oy in 0..SIZE {
        for ox in 0..SIZE {
            let (sx, sy) = inv.apply((ox as f32, oy as f32));
            if sx < -1.0 || sy < -1.0 || sx > w as f32 || sy > h as f32 {
                continue; // außerhalb: schwarz (wie OpenCV warpAffine)
            }
            let (x0, y0) = (sx.floor() as i64, sy.floor() as i64);
            let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
            let (p00, p10, p01, p11) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
            let mut c = [0u8; 3];
            for k in 0..3 {
                let v = p00[k] * (1.0 - fx) * (1.0 - fy) + p10[k] * fx * (1.0 - fy) + p01[k] * (1.0 - fx) * fy + p11[k] * fx * fy;
                c[k] = v.round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(ox, oy, image::Rgb(c));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_recovers_transform() {
        let t = Similarity { a: 0.8, b: 0.3, tx: 5.0, ty: -2.0 };
        let src: Vec<(f32, f32)> = vec![(10.0, 10.0), (50.0, 12.0), (30.0, 30.0), (15.0, 50.0), (45.0, 52.0)];
        let dst: Vec<(f32, f32)> = src.iter().map(|&p| t.apply(p)).collect();
        let e = Similarity::estimate(&src, &dst).unwrap();
        assert!((e.a - t.a).abs() < 1e-4 && (e.b - t.b).abs() < 1e-4 && (e.tx - t.tx).abs() < 1e-3 && (e.ty - t.ty).abs() < 1e-3, "{e:?}");
        let back = e.inverse().apply(e.apply((7.0, 9.0)));
        assert!((back.0 - 7.0).abs() < 1e-3 && (back.1 - 9.0).abs() < 1e-3);
    }

    #[test]
    fn aligns_template_to_itself() {
        let mut img = RgbImage::new(112, 112);
        img.put_pixel(56, 71, image::Rgb([255, 0, 0]));
        let out = align(&img, &TEMPLATE).unwrap();
        assert_eq!(out.get_pixel(56, 71).0[0], 255);
    }
}
