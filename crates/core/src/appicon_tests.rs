//! Tests und Vorschau für `appicon` (eigene Datei, weil `appicon.rs` auch in
//! Programme ohne `image`-Abhängigkeit eingebunden wird).

use crate::appicon::*;

fn at(px: &[u8], n: u32, x: u32, y: u32) -> [u8; 4] {
    let o = ((y * n + x) * 4) as usize;
    [px[o], px[o + 1], px[o + 2], px[o + 3]]
}

#[test]
fn tiles_have_transparent_corners_and_white_glyph() {
    for app in App::ALL {
        for n in [16, 32, 64, 256] {
            let px = rgba(app, n);
            assert!(at(&px, n, 0, 0)[3] < 40, "{app:?} {n}");
            assert_eq!(at(&px, n, n / 2, n / 10)[3], 255, "{app:?} {n} Kachel oben");
        }
        // Motiv weiß in der Mitte (Kamera: Ring/Punkt; Stern; Rahmen unten)
        let n = 256;
        let px = rgba(app, n);
        let probe = match app {
            App::Sync => (50, 128),       // SD-Karte
            App::Lib => (128 - 50, 128 - 50), // Foto oben links (Türkis)
            App::Viewer => (128, 44 + 6),  // heller Bildrahmen oben
            App::Sims => (60, 72),         // Schiene des oberen Reglers
        };
        let c = at(&px, n, probe.0, probe.1);
        assert!(c[3] == 255 && c.iter().take(3).any(|&v| v > 150), "{app:?} {c:?}");
    }
}

#[test]
fn ico_layout() {
    let ico = ico(App::Lib, &[16, 32, 256]);
    assert_eq!(&ico[0..6], &[0, 0, 1, 0, 3, 0]);
    assert_eq!(ico[6 + 32], 0);
    let off = u32::from_le_bytes(ico[6 + 12..6 + 16].try_into().unwrap()) as usize;
    assert_eq!(off, 6 + 16 * 3);
}

/// Vorschau: `APPICON_OUT=<ordner> cargo test -p fotocore appicon_preview -- --ignored`
#[test]
#[ignore]
fn appicon_preview() {
    let Some(dir) = std::env::var_os("APPICON_OUT") else { return };
    let dir = std::path::PathBuf::from(dir);
    // Übersicht: je Programm 256, 64, 48, 32, 24, 16 nebeneinander
    let sizes = [256u32, 64, 48, 32, 24, 16];
    let w: u32 = sizes.iter().sum::<u32>() + 20 * (sizes.len() as u32 + 1);
    let h = (256 + 20) * App::ALL.len() as u32 + 20;
    for (bg, name) in [([243u8, 243, 243], "light"), ([32u8, 32, 32], "dark")] {
        let mut sheet = image::RgbaImage::from_pixel(w, h, image::Rgba([bg[0], bg[1], bg[2], 255]));
        for (row, app) in App::ALL.into_iter().enumerate() {
            let mut x = 20;
            for &n in &sizes {
                let img = image::RgbaImage::from_raw(n, n, rgba(app, n)).unwrap();
                let y = 20 + row as u32 * 276 + (256 - n) / 2;
                image::imageops::overlay(&mut sheet, &img, x as i64, y as i64);
                x += n + 20;
            }
        }
        sheet.save(dir.join(format!("appicons-{name}.png"))).unwrap();
    }
}
