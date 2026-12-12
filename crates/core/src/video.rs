//! Videos über die Windows-Shell: Vorschaubild und Eigenschaften (Dauer, Größe).
//!
//! Die Shell nutzt die installierten Codecs (Media Foundation, Codec-Erweiterungen
//! aus dem Store …), so wie der Explorer seine Miniaturen erzeugt.

use std::path::Path;

use anyhow::Result;
#[cfg(windows)]
use anyhow::{anyhow, bail};
use image::DynamicImage;
#[cfg(windows)]
use image::RgbImage;
#[cfg(windows)]
use windows::core::HSTRING;
#[cfg(windows)]
use windows::Win32::Foundation::SIZE;
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HGDIOBJ,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{IShellItem2, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY};

#[cfg(windows)]
thread_local! {
    static COM_INIT: () = unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        // Auf dem UI-Thread ist COM schon als STA initialisiert – der Fehler ist dann egal.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    };
}

/// Vorschaubild eines Videos – unter macOS/Linux nicht verfügbar (Platzhalter in der Galerie).
#[cfg(not(windows))]
pub fn thumbnail(_path: &Path, _size: u32) -> Result<DynamicImage> {
    Err(anyhow::anyhow!("Video-Vorschaubilder gibt es nur unter Windows"))
}

/// Eigenschaften eines Videos – unter macOS/Linux unbekannt (VLC liefert die Dauer beim Abspielen).
#[cfg(not(windows))]
pub fn info(_path: &Path) -> VideoInfo {
    VideoInfo::default()
}

/// Vorschaubild eines Videos (längste Kante höchstens `size`).
#[cfg(windows)]
pub fn thumbnail(path: &Path, size: u32) -> Result<DynamicImage> {
    COM_INIT.with(|_| {});
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let s = size as i32;
        let hbmp = factory
            .GetImage(SIZE { cx: s, cy: s }, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY)
            .map_err(|e| anyhow!("Kein Vorschaubild (fehlt ein Codec?): {e}"))?;
        let obj = HGDIOBJ(hbmp.0);
        let result = (|| {
            let mut bm = BITMAP::default();
            if GetObjectW(obj, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
                bail!("GetObject fehlgeschlagen");
            }
            let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
            if w <= 0 || h <= 0 {
                bail!("leeres Vorschaubild");
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // von oben nach unten
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; w as usize * h as usize * 4];
            let dc = GetDC(None);
            let lines = GetDIBits(dc, hbmp, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            if lines == 0 {
                bail!("GetDIBits fehlgeschlagen");
            }
            Ok(DynamicImage::ImageRgb8(bgra_to_rgb(w as u32, h as u32, &bgra)))
        })();
        let _ = DeleteObject(obj);
        result
    }
}

#[cfg(windows)]
fn bgra_to_rgb(w: u32, h: u32, bgra: &[u8]) -> RgbImage {
    let rgb: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    RgbImage::from_raw(w, h, rgb).expect("Größe passt")
}

/// Eigenschaften eines Videos aus dem Windows-Eigenschaftssystem.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VideoInfo {
    /// Dauer in Sekunden
    pub duration: Option<f64>,
    /// Bildgröße in Pixeln
    pub size: Option<[u32; 2]>,
}

#[cfg(windows)]
pub fn info(path: &Path) -> VideoInfo {
    use windows::Win32::Storage::EnhancedStorage::{PKEY_Media_Duration, PKEY_Video_FrameHeight, PKEY_Video_FrameWidth};
    COM_INIT.with(|_| {});
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(&HSTRING::from(path.as_os_str()), None) else {
            return VideoInfo::default();
        };
        // Dauer in 100-ns-Einheiten
        let duration = item.GetUInt64(&PKEY_Media_Duration).ok().filter(|&d| d > 0).map(|d| d as f64 / 10_000_000.0);
        let size = match (item.GetUInt32(&PKEY_Video_FrameWidth), item.GetUInt32(&PKEY_Video_FrameHeight)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => Some([w, h]),
            _ => None,
        };
        VideoInfo { duration, size }
    }
}

/// Dauer als „m:ss“ bzw. „h:mm:ss“.
pub fn fmt_duration(secs: f64) -> String {
    let t = secs.max(0.0).floor() as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(0.0), "0:00");
        assert_eq!(fmt_duration(9.9), "0:09");
        assert_eq!(fmt_duration(83.0), "1:23");
        assert_eq!(fmt_duration(3723.4), "1:02:03");
        assert_eq!(fmt_duration(-3.0), "0:00");
    }

    #[test]
    #[cfg(windows)]
    fn bgra_conversion() {
        let img = bgra_to_rgb(2, 1, &[1, 2, 3, 0, 10, 20, 30, 255]);
        assert_eq!(img.as_raw(), &[3, 2, 1, 30, 20, 10]);
    }

    /// `FOTOVIEWER_TEST_VIDEO=<datei.mov> cargo test -p fotocore shell_video -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn shell_video() {
        let Some(p) = std::env::var_os("FOTOVIEWER_TEST_VIDEO") else { return };
        let p = std::path::PathBuf::from(p);
        let i = info(&p);
        println!("{i:?}");
        let t = thumbnail(&p, 512).unwrap();
        println!("Vorschau {}×{}", t.width(), t.height());
        assert!(t.width().max(t.height()) <= 512);
    }
}
