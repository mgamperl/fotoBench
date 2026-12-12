//! fotoSync-Logo (RGBA, beliebige Größe): blaue Kachel, weiße Kamera mit Sync-Pfeilen.
//! Gezeichnet von `core/src/appicon.rs` (per `#[path]`, weil `build.rs` diese Datei
//! ebenfalls einbindet und dort `fotocore` nicht verfügbar ist).

#[path = "../../core/src/appicon.rs"]
mod appicon;

pub const SIZE: u32 = 32;

/// Tray-/Fenster-Symbol in 32 px. `badge`: farbiger Punkt unten rechts.
pub fn rgba(badge: Option<[u8; 3]>) -> Vec<u8> {
    logo(SIZE, badge)
}

/// Logo in `size`×`size` Pixeln (gemeinsamer Stil, `fotocore::appicon`).
pub fn logo(size: u32, badge: Option<[u8; 3]>) -> Vec<u8> {
    appicon::rgba_badge(appicon::App::Sync, size, badge)
}

/// Windows-ICO mit mehreren Größen – für das EXE-Symbol.
#[allow(dead_code)]
pub fn ico(sizes: &[u32]) -> Vec<u8> {
    appicon::ico(appicon::App::Sync, sizes)
}

/// Minimaler PNG-Encoder (unkomprimierte Deflate-Blöcke).
#[allow(dead_code)] // nur Tests
pub(crate) fn png(size: u32, rgba: &[u8]) -> Vec<u8> {
    png_wh(size, size, rgba)
}

/// PNG mit beliebiger Breite/Höhe.
pub(crate) fn png_wh(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let row = width as usize * 4;
    let mut raw = Vec::with_capacity(height as usize * (row + 1));
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
    }
    // zlib: Header, Stored-Blöcke, Adler32
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(if i + 1 == chunks.len() { 1 } else { 0 });
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn logo_and_ico() {
        let l = super::logo(64, None);
        assert_eq!(l.len(), 64 * 64 * 4);
        assert_eq!(l[3], 0, "Ecke transparent");
        let mid = (32 * 64 + 32) * 4;
        assert_eq!(l[mid + 3], 255);
        let ico = super::ico(&[16, 32, 256]);
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 3, 0]);
        if let Ok(dir) = std::env::var("FOTOSYNC_LOGO_OUT") {
            std::fs::write(format!("{dir}/fotosync.ico"), &ico).unwrap();
            std::fs::write(format!("{dir}/fotosync-256.png"), super::png(256, &super::logo(256, None))).unwrap();
        }
    }
}
