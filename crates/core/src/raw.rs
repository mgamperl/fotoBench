//! Kamera-RAWs: eingebettete JPEG-Vorschau und EXIF-Daten.
//!
//! fotoBench entwickelt RAWs nicht selbst, sondern zeigt das JPEG, das jede Kamera in die
//! RAW-Datei schreibt (meist in voller Auflösung oder zumindest Bildschirmgröße). Dieses
//! Modul findet es und liest die EXIF-Daten, ohne die ganze Datei zu laden:
//!
//! * **RAF** (Fujifilm): fester Kopf, Offset/Länge des JPEG bei Byte 84.
//! * **TIFF-basiert** (NEF/NRW, CR2, ARW/SR2/SRF, DNG, PEF, SRW, 3FR, ERF, IIQ, MOS, KDC,
//!   DCR, RWL sowie ORF und RW2 mit eigener Kennung im Kopf): alle IFDs samt SubIFDs
//!   durchsuchen (JPEGInterchangeFormat, JPEG-Streifen, Panasonic „JpgFromRaw“ 0x2E) und
//!   die Vorschauen in den Herstellerdaten (Olympus/OM, Pentax, Nikon).
//! * **CR3** (Canon, ISO-BMFF): das volle JPEG der ersten Spur und die `PRVW`-Vorschau,
//!   EXIF aus den Kästen `CMT1`–`CMT4`.
//!
//! Gewählt wird das größte JPEG, das sich mit einem normalen Decoder lesen lässt
//! (verlustfreie JPEG-Rohdaten, z. B. in DNG/CR2, fallen heraus). Weil die eingebetteten
//! Bilder meist ungedreht sind und keine eigene Ausrichtung tragen, schreibt
//! [`read_preview`] die Ausrichtung der RAW-Datei als kleines EXIF-Segment in das JPEG –
//! so drehen alle Verbraucher (Vorschau, fotoViewer, Gesichter, Qualität) es richtig.
//!
//! Was hier nicht gefunden wird (CRW, MRW, X3F, RAWs ohne Vorschau), zeigt der fotoViewer
//! über die Windows-„Raw-Bilderweiterung“ an.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{bail, Context, Result};

/// Lage eines eingebetteten JPEG in der Datei.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Embedded {
    pub offset: u64,
    pub len: u64,
    /// Bildgröße laut SOF-Segment (ungedreht)
    pub width: u32,
    pub height: u32,
    /// EXIF-Ausrichtung der RAW-Datei (1–8, 0 = unbekannt/steht im JPEG selbst)
    pub orientation: u16,
}

/// Größtes noch sinnvolles eingebettetes JPEG.
const MAX_JPEG: u64 = 128 * 1024 * 1024;

/// Ist die Datei eine RAW-Datei, deren Vorschau dieses Modul kennt (nach Dateikopf)?
pub fn is_raw_container(head: &[u8]) -> bool {
    head.starts_with(b"FUJIFILMCCD-RAW") || tiff_header(head).is_some() || is_cr3(head)
}

/// Sucht das größte lesbare eingebettete JPEG einer RAW-Datei.
pub fn find_preview(path: &Path) -> Option<Embedded> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut head = [0u8; 92];
    let n = read_at(&mut f, 0, &mut head).ok()?;
    let head = &head[..n];
    if head.starts_with(b"FUJIFILMCCD-RAW") && n == 92 {
        let off = u32::from_be_bytes(head[84..88].try_into().ok()?) as u64;
        let len = u32::from_be_bytes(head[88..92].try_into().ok()?) as u64;
        // Das JPEG im RAF trägt eigene EXIF-Daten samt Ausrichtung
        return check_jpeg(&mut f, file_len, off, len).map(|(w, h)| Embedded { offset: off, len, width: w, height: h, orientation: 0 });
    }
    let mut cands = Vec::new();
    let orientation = if let Some(le) = tiff_header(head) {
        Tiff { f: &mut f, le, base: 0, file_len, seen: HashSet::new() }.collect(&mut cands)
    } else if is_cr3(head) {
        cr3_collect(&mut f, file_len, &mut cands)
    } else {
        return None;
    };
    let mut best: Option<Embedded> = None;
    for (off, len) in cands {
        let len = len.min(file_len.saturating_sub(off));
        let Some((w, h)) = check_jpeg(&mut f, file_len, off, len) else { continue };
        let area = w as u64 * h as u64;
        if best.is_none_or(|b| area > b.width as u64 * b.height as u64 || (area == b.width as u64 * b.height as u64 && len > b.len)) {
            best = Some(Embedded { offset: off, len, width: w, height: h, orientation });
        }
    }
    best
}

/// JPEG-Bytes der größten Vorschau, mit der Ausrichtung der RAW-Datei. `None`, wenn die
/// Datei keine bekannte RAW-Datei ist oder keine Vorschau hat.
pub fn read_preview(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(e) = find_preview(path) else { return Ok(None) };
    if e.len > MAX_JPEG {
        bail!("Eingebettetes JPEG zu groß ({} Bytes)", e.len);
    }
    let mut f = File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    f.seek(SeekFrom::Start(e.offset))?;
    let mut buf = vec![0u8; e.len as usize];
    f.read_exact(&mut buf).with_context(|| format!("{}: eingebettetes JPEG lesen", path.display()))?;
    Ok(Some(with_orientation(buf, e.orientation)))
}

/// Anfang (höchstens `max` Bytes) der größten Vorschau, mit der Ausrichtung der RAW-Datei –
/// für Abmessungen, EXIF und Fokuspunkt, ohne das ganze JPEG zu lesen.
pub fn read_preview_head(path: &Path, max: u64) -> Option<Vec<u8>> {
    let e = find_preview(path)?;
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(e.offset)).ok()?;
    let mut buf = Vec::new();
    f.take(e.len.min(max)).read_to_end(&mut buf).ok()?;
    Some(with_orientation(buf, e.orientation))
}

// ---------------------------------------------------------------------------
// Ausrichtung ins JPEG schreiben
// ---------------------------------------------------------------------------

/// EXIF-Ausrichtung eines JPEG (`None` = keine EXIF-Daten oder kein Eintrag).
fn jpeg_orientation(jpeg: &[u8]) -> Option<u32> {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(jpeg))
        .ok()?
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)?
        .value
        .get_uint(0)
}

/// Setzt die Ausrichtung `o` (2–8) in ein JPEG, falls es nicht schon dieselbe trägt: vorhandene
/// EXIF-Segmente fallen weg (die RAW-Datei hat ohnehin die vollständigen EXIF-Daten), ein
/// minimales EXIF-Segment mit nur der Ausrichtung kommt direkt hinter SOI.
pub fn with_orientation(jpeg: Vec<u8>, o: u16) -> Vec<u8> {
    if !(2..=8).contains(&o) || jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] || jpeg_orientation(&jpeg) == Some(o as u32) {
        return jpeg;
    }
    // TIFF (II, ein IFD mit einem Eintrag 0x0112 SHORT)
    let mut tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    tiff.extend_from_slice(&o.to_le_bytes());
    tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    replace_exif(&jpeg, &tiff).unwrap_or(jpeg)
}

/// Setzt die EXIF-Daten einer RAW-Datei (Kamera, Objektiv, Aufnahmedaten, GPS, Ausrichtung)
/// in ein JPEG, z. B. in ein repariertes eingebettetes JPEG, das als eigene Datei gespeichert
/// wird. Bild- und Streifenangaben der RAW-Daten und die Herstellerdaten bleiben weg.
/// Unverändert zurück, wenn es keine RAW-EXIF-Daten gibt oder sie nicht in ein Segment passen.
pub fn with_raw_exif(jpeg: Vec<u8>, raw: &Path) -> Vec<u8> {
    match raw_exif_tiff(raw) {
        Some(tiff) => replace_exif(&jpeg, &tiff).unwrap_or(jpeg),
        None => jpeg,
    }
}

/// Die EXIF-Daten einer RAW-Datei wie bei [`with_raw_exif`] als TIFF-Block (für ein neu
/// kodiertes Bild, z. B. nach dem Zuschneiden). `None` ohne RAW-EXIF-Daten.
pub fn raw_exif_tiff(raw: &Path) -> Option<Vec<u8>> {
    let e = exif(raw)?;
    // aus IFD0 nur beschreibende Felder; Exif- und GPS-IFD ohne Zeiger und Herstellerdaten
    const TIFF_KEEP: [u16; 9] = [0x010E, 0x010F, 0x0110, 0x0112, 0x011A, 0x011B, 0x0128, 0x0131, 0x0132];
    let fields: Vec<&exif::Field> = e
        .fields()
        .filter(|f| f.ifd_num == exif::In::PRIMARY)
        .filter(|f| match f.tag.context() {
            exif::Context::Tiff => TIFF_KEEP.contains(&f.tag.number()) || matches!(f.tag.number(), 0x013B | 0x8298),
            exif::Context::Exif => !matches!(f.tag.number(), 0x927C | 0xA005),
            exif::Context::Gps => true,
            _ => false,
        })
        .collect();
    if fields.is_empty() {
        return None;
    }
    let mut w = exif::experimental::Writer::new();
    for f in &fields {
        w.push_field(f);
    }
    let mut buf = Cursor::new(Vec::new());
    if let Err(err) = w.write(&mut buf, true) {
        log::info!("EXIF aus {} übernehmen: {err}", raw.display());
        return None;
    }
    Some(buf.into_inner())
}

/// Ersetzt die EXIF-Segmente von `jpeg` durch eines mit dem TIFF-Block `tiff` (direkt hinter
/// SOI). `None`, wenn `jpeg` kein JPEG ist oder `tiff` nicht in ein Segment passt.
fn replace_exif(jpeg: &[u8], tiff: &[u8]) -> Option<Vec<u8>> {
    if jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] || tiff.len() + 8 > u16::MAX as usize {
        return None;
    }
    let mut app1 = vec![0xFF, 0xE1, 0, 0];
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(tiff);
    let seg_len = (app1.len() - 2) as u16;
    app1[2..4].copy_from_slice(&seg_len.to_be_bytes());

    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    // Segmente bis zum Bildbeginn (SOS) übernehmen, EXIF-Segmente auslassen
    let mut i = 2;
    while i + 4 <= jpeg.len() && jpeg[i] == 0xFF {
        let m = jpeg[i + 1];
        if m == 0xDA || m == 0xD9 || (0xD0..=0xD7).contains(&m) {
            break;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        let end = (i + 2 + len).min(jpeg.len());
        let is_exif = m == 0xE1 && jpeg.get(i + 4..i + 10) == Some(b"Exif\0\0");
        if !is_exif {
            out.extend_from_slice(&jpeg[i..end]);
        }
        i = end;
    }
    out.extend_from_slice(&jpeg[i.min(jpeg.len())..]);
    Some(out)
}

// ---------------------------------------------------------------------------
// JPEG prüfen
// ---------------------------------------------------------------------------

fn read_at(f: &mut File, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    f.seek(SeekFrom::Start(off))?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Prüft, ob bei `off` ein mit normalen Decodern lesbares JPEG beginnt (SOF0/1/2, also
/// kein verlustfreies RAW-JPEG), und liefert seine Größe. Läuft die Segmente per Seek ab.
fn check_jpeg(f: &mut File, file_len: u64, off: u64, len: u64) -> Option<(u32, u32)> {
    if len < 128 || len > MAX_JPEG || off.checked_add(len)? > file_len {
        return None;
    }
    let mut b = [0u8; 2];
    if read_at(f, off, &mut b).ok()? != 2 || b != [0xFF, 0xD8] {
        return None;
    }
    let mut pos = off + 2;
    for _ in 0..64 {
        let mut h = [0u8; 9];
        if read_at(f, pos, &mut h).ok()? < 4 || h[0] != 0xFF {
            return None;
        }
        let m = h[1];
        if m == 0xFF {
            pos += 1;
            continue;
        }
        let seg = u16::from_be_bytes([h[2], h[3]]) as u64;
        match m {
            0xC0..=0xC2 => {
                let hh = u16::from_be_bytes([h[5], h[6]]) as u32;
                let w = u16::from_be_bytes([h[7], h[8]]) as u32;
                return (w >= 16 && hh >= 16).then_some((w, hh));
            }
            // verlustfrei, arithmetisch, hierarchisch: kein Vorschaubild
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xDA | 0xD9 => return None,
            _ => {}
        }
        pos += 2 + seg;
        if pos >= off + len {
            return None;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// TIFF-basierte RAWs
// ---------------------------------------------------------------------------

/// Byte-Reihenfolge eines TIFF-artigen Kopfs (`Some(true)` = Little Endian). Erkennt auch
/// ORF („IIRO“, „IIRS“, „MMOR“) und RW2/RWL („IIU\0“).
fn tiff_header(h: &[u8]) -> Option<bool> {
    if h.len() < 8 {
        return None;
    }
    let le = match &h[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let magic = if le { u16::from_le_bytes([h[2], h[3]]) } else { u16::from_be_bytes([h[2], h[3]]) };
    matches!(magic, 42 | 0x4F52 | 0x5352 | 0x55).then_some(le)
}

/// Ist die Datei ein Canon CR3 (ISO-BMFF mit Marke „crx “)?
fn is_cr3(h: &[u8]) -> bool {
    h.len() >= 12 && &h[4..8] == b"ftyp" && &h[8..12] == b"crx "
}

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// Die vier Wertbytes des Eintrags (Wert selbst oder Offset)
    raw: [u8; 4],
}

struct Tiff<'a> {
    f: &'a mut File,
    le: bool,
    /// Bezugspunkt für Offsets (0 bei der Datei, sonst z. B. Beginn der Herstellerdaten)
    base: u64,
    file_len: u64,
    seen: HashSet<u64>,
}

impl Tiff<'_> {
    fn u16(&self, b: [u8; 2]) -> u16 {
        if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
    }
    fn u32(&self, b: [u8; 4]) -> u32 {
        if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }
    }
    fn read_u32(&mut self, abs: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        (read_at(self.f, abs, &mut b).ok()? == 4).then(|| self.u32(b))
    }

    /// Erster Wert eines Eintrags als Zahl (SHORT/LONG/IFD).
    fn value(&self, e: &Entry) -> u32 {
        match e.typ {
            3 | 8 => self.u16([e.raw[0], e.raw[1]]) as u32,
            _ => self.u32(e.raw),
        }
    }

    /// Alle Werte eines LONG/IFD-Eintrags (z. B. SubIFDs).
    fn values(&mut self, e: &Entry) -> Vec<u32> {
        if e.count <= 1 || e.typ == 3 {
            return vec![self.value(e)];
        }
        let off = self.base + self.u32(e.raw) as u64;
        (0..e.count.min(16) as u64).filter_map(|i| self.read_u32(off + i * 4)).collect()
    }

    /// Liest die Einträge eines IFD (absolute Position) und den Offset des nächsten IFD.
    fn ifd(&mut self, abs: u64) -> Option<(Vec<Entry>, u32)> {
        if abs + 2 > self.file_len || !self.seen.insert(abs) {
            return None;
        }
        let mut c = [0u8; 2];
        read_at(self.f, abs, &mut c).ok()?;
        let count = self.u16(c) as usize;
        if count == 0 || count > 1000 {
            return None;
        }
        let mut buf = vec![0u8; count * 12 + 4];
        let n = read_at(self.f, abs + 2, &mut buf).ok()?;
        if n < count * 12 {
            return None;
        }
        let entries = (0..count)
            .map(|i| {
                let b = &buf[i * 12..i * 12 + 12];
                Entry { tag: self.u16([b[0], b[1]]), typ: self.u16([b[2], b[3]]), count: self.u32([b[4], b[5], b[6], b[7]]), raw: [b[8], b[9], b[10], b[11]] }
            })
            .collect();
        let next = if n >= count * 12 + 4 { self.u32(buf[count * 12..count * 12 + 4].try_into().ok()?) } else { 0 };
        Some((entries, next))
    }

    /// Sammelt alle JPEG-Kandidaten (absolute Offsets) der Datei; liefert die Ausrichtung aus IFD0.
    fn collect(&mut self, out: &mut Vec<(u64, u64)>) -> u16 {
        let mut hdr = [0u8; 4];
        if read_at(self.f, 4, &mut hdr).ok() != Some(4) {
            return 0;
        }
        let mut next = self.u32(hdr) as u64;
        let mut orientation = 0;
        for i in 0..16 {
            if next == 0 {
                break;
            }
            let Some((entries, n)) = self.ifd(next) else { break };
            if i == 0 {
                orientation = entries.iter().find(|e| e.tag == 0x0112).map(|e| self.value(e) as u16).unwrap_or(0);
            }
            self.scan(&entries, out, 0);
            next = n as u64;
        }
        orientation
    }

    /// Durchsucht ein IFD nach JPEGs und steigt in SubIFDs, EXIF-IFD und Herstellerdaten ab.
    fn scan(&mut self, entries: &[Entry], out: &mut Vec<(u64, u64)>, depth: u32) {
        let get = |tag: u16| entries.iter().find(|e| e.tag == tag);
        // JPEGInterchangeFormat / -Length
        if let (Some(s), Some(l)) = (get(0x0201), get(0x0202)) {
            out.push((self.base + self.value(s) as u64, self.value(l) as u64));
        }
        // Ein einzelner JPEG-komprimierter Streifen (z. B. CR2, DNG-Vorschau)
        if let (Some(c), Some(s), Some(l)) = (get(0x0103), get(0x0111), get(0x0117))
            && matches!(self.value(c), 6 | 7 | 99)
            && s.count == 1
        {
            out.push((self.base + self.value(s) as u64, self.value(l) as u64));
        }
        // Panasonic RW2/Leica RWL: JpgFromRaw (UNDEFINED, Länge = Anzahl)
        if let Some(j) = get(0x002E)
            && j.typ == 7
        {
            out.push((self.base + self.u32(j.raw) as u64, j.count as u64));
        }
        if depth >= 4 {
            return;
        }
        // SubIFDs
        if let Some(e) = get(0x014A) {
            for off in self.values(e) {
                if let Some((sub, _)) = self.ifd(self.base + off as u64) {
                    self.scan(&sub, out, depth + 1);
                }
            }
        }
        // EXIF-IFD → Herstellerdaten
        if let Some(e) = get(0x8769) {
            let off = self.base + self.value(e) as u64;
            if let Some((exif, _)) = self.ifd(off) {
                if let Some(mn) = exif.iter().find(|e| e.tag == 0x927C) {
                    let mn_off = self.base + self.u32(mn.raw) as u64;
                    self.makernote(mn_off, mn.count as u64, out);
                }
                self.scan(&exif, out, depth + 1);
            }
        }
    }

    /// Vorschauen in den Herstellerdaten: Olympus/OM (CameraSettings 0x2020 → 0x101/0x102),
    /// Pentax (0x0004/0x0003), Nikon (PreviewIFD 0x0011 → 0x201/0x202). Weil die Offsets je
    /// nach Hersteller und Alter mal relativ zu den Herstellerdaten, mal zur Datei zählen,
    /// kommen beide Lesarten als Kandidaten dazu; [`check_jpeg`] sortiert Falsches aus.
    fn makernote(&mut self, mn: u64, len: u64, out: &mut Vec<(u64, u64)>) {
        let mut h = [0u8; 18];
        if len < 18 || read_at(self.f, mn, &mut h).ok() != Some(18) {
            return;
        }
        let order = |b: &[u8]| match b {
            b"II" => Some(true),
            b"MM" => Some(false),
            _ => None,
        };
        // (Beginn des IFD, Byte-Reihenfolge, Bezugspunkt der Offsets)
        let (ifd, le, rel) = if h.starts_with(b"OLYMPUS\0") {
            let Some(le) = order(&h[8..10]) else { return };
            (mn + 12, le, mn)
        } else if h.starts_with(b"OM SYSTEM\0\0\0") {
            let Some(le) = order(&h[12..14]) else { return };
            (mn + 16, le, mn)
        } else if h.starts_with(b"OLYMP\0") || h.starts_with(b"EPSON\0") {
            (mn + 8, self.le, self.base)
        } else if h.starts_with(b"AOC\0") {
            let le = order(&h[4..6]).unwrap_or(self.le);
            (mn + 6, le, mn)
        } else if h.starts_with(b"PENTAX \0") {
            let Some(le) = order(&h[8..10]) else { return };
            (mn + 10, le, mn)
        } else if h.starts_with(b"Nikon\0\x02") {
            let Some(le) = order(&h[10..12]) else { return };
            let mut off = [0u8; 4];
            off.copy_from_slice(&h[14..18]);
            let first = if le { u32::from_le_bytes(off) } else { u32::from_be_bytes(off) };
            (mn + 10 + first as u64, le, mn + 10)
        } else {
            return;
        };
        let file_base = self.base;
        let mut sub = Tiff { f: &mut *self.f, le, base: rel, file_len: self.file_len, seen: std::mem::take(&mut self.seen) };
        let mut rel_cands = Vec::new();
        sub.makernote_ifd(ifd, &mut rel_cands, 0);
        self.seen = std::mem::take(&mut sub.seen);
        for (off, l) in rel_cands {
            out.push((rel + off, l));
            if rel != file_base {
                out.push((file_base + off, l));
            }
        }
    }

    /// Sucht in einem IFD der Herstellerdaten Start/Länge-Paare (Offsets relativ, ohne Bezugspunkt).
    fn makernote_ifd(&mut self, abs: u64, out: &mut Vec<(u64, u64)>, depth: u32) {
        let Some((entries, _)) = self.ifd(abs) else { return };
        let get = |tag: u16| entries.iter().find(|e| e.tag == tag);
        for (start, len) in [(0x0201, 0x0202), (0x0101, 0x0102), (0x0004, 0x0003)] {
            if let (Some(s), Some(l)) = (get(start), get(len))
                && s.count == 1
                && l.count == 1
            {
                out.push((self.value(s) as u64, self.value(l) as u64));
            }
        }
        if depth < 2 {
            for tag in [0x2020u16, 0x0011] {
                if let Some(e) = get(tag) {
                    let off = self.base + self.value(e) as u64;
                    self.makernote_ifd(off, out, depth + 1);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Canon CR3 (ISO-BMFF)
// ---------------------------------------------------------------------------

/// Canon-Metadaten-Kasten in `moov` (CMT1–CMT4, THMB).
const UUID_CANON: [u8; 16] = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
/// Kasten mit der Vorschau `PRVW` (1620×1080).
const UUID_PREVIEW: [u8; 16] = [0xea, 0xf4, 0x2b, 0x5e, 0x1c, 0x98, 0x4b, 0x88, 0xb9, 0xfb, 0xb7, 0xdc, 0x40, 0x6e, 0x4d, 0x16];

/// Ein Kasten: Typ, (uuid), Inhaltsbeginn, Ende.
struct BoxHdr {
    typ: [u8; 4],
    uuid: Option<[u8; 16]>,
    start: u64,
    end: u64,
}

/// Liest die Kästen in `[start, end)`.
fn boxes(f: &mut File, start: u64, end: u64) -> Vec<BoxHdr> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos + 8 <= end && out.len() < 256 {
        let mut h = [0u8; 32];
        let Ok(n) = read_at(f, pos, &mut h) else { break };
        if n < 8 {
            break;
        }
        let mut size = u32::from_be_bytes(h[0..4].try_into().unwrap()) as u64;
        let typ: [u8; 4] = h[4..8].try_into().unwrap();
        let mut hdr = 8;
        if size == 1 {
            if n < 16 {
                break;
            }
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            hdr = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < hdr || pos + size > end {
            break;
        }
        let mut uuid = None;
        if &typ == b"uuid" && n >= hdr as usize + 16 {
            uuid = Some(h[hdr as usize..hdr as usize + 16].try_into().unwrap());
            hdr += 16;
        }
        out.push(BoxHdr { typ, uuid, start: pos + hdr, end: pos + size });
        pos += size;
    }
    out
}

fn child<'a>(list: &'a [BoxHdr], typ: &[u8; 4]) -> Option<&'a BoxHdr> {
    list.iter().find(|b| &b.typ == typ)
}

/// Bereich (Beginn, Ende) der Canon-Kästen CMT1–CMT4 in `moov`.
fn cr3_cmt(f: &mut File, file_len: u64) -> Vec<([u8; 4], u64, u64)> {
    let top = boxes(f, 0, file_len);
    let Some(moov) = child(&top, b"moov") else { return Vec::new() };
    let moov_children = boxes(f, moov.start, moov.end);
    let Some(canon) = moov_children.iter().find(|b| b.uuid == Some(UUID_CANON)) else { return Vec::new() };
    boxes(f, canon.start, canon.end).into_iter().filter(|b| b.typ.starts_with(b"CMT")).map(|b| (b.typ, b.start, b.end)).collect()
}

/// JPEG-Kandidaten eines CR3; liefert die Ausrichtung aus CMT1.
fn cr3_collect(f: &mut File, file_len: u64, out: &mut Vec<(u64, u64)>) -> u16 {
    let top = boxes(f, 0, file_len);
    // PRVW-Vorschau
    if let Some(u) = top.iter().find(|b| b.uuid == Some(UUID_PREVIEW)) {
        let mut buf = vec![0u8; 128.min((u.end - u.start) as usize)];
        if let Ok(n) = read_at(f, u.start, &mut buf)
            && let Some(p) = buf[..n].windows(4).position(|w| w == b"PRVW")
            && let Some(s) = buf[p..n].windows(3).position(|w| w == [0xFF, 0xD8, 0xFF])
        {
            let off = u.start + (p + s) as u64;
            out.push((off, u.end - off));
        }
    }
    // Volles JPEG: erste Spur, erster Abschnitt (stco/co64 + stsz)
    if let Some(moov) = child(&top, b"moov") {
        let kids = boxes(f, moov.start, moov.end);
        if let Some(trak) = child(&kids, b"trak") {
            let stbl = (|| {
                let mdia = boxes(f, trak.start, trak.end).into_iter().find(|b| &b.typ == b"mdia")?;
                let minf = boxes(f, mdia.start, mdia.end).into_iter().find(|b| &b.typ == b"minf")?;
                boxes(f, minf.start, minf.end).into_iter().find(|b| &b.typ == b"stbl")
            })();
            if let Some(stbl) = stbl {
                let parts = boxes(f, stbl.start, stbl.end);
                let mut size = None;
                if let Some(stsz) = child(&parts, b"stsz") {
                    let mut b = [0u8; 16];
                    if read_at(f, stsz.start, &mut b).ok() == Some(16) {
                        let fixed = u32::from_be_bytes(b[4..8].try_into().unwrap());
                        size = Some(if fixed != 0 { fixed } else { u32::from_be_bytes(b[12..16].try_into().unwrap()) } as u64);
                    }
                }
                let mut off = None;
                if let Some(co) = child(&parts, b"co64") {
                    let mut b = [0u8; 16];
                    if read_at(f, co.start, &mut b).ok() == Some(16) {
                        off = Some(u64::from_be_bytes(b[8..16].try_into().unwrap()));
                    }
                } else if let Some(co) = child(&parts, b"stco") {
                    let mut b = [0u8; 12];
                    if read_at(f, co.start, &mut b).ok() == Some(12) {
                        off = Some(u32::from_be_bytes(b[8..12].try_into().unwrap()) as u64);
                    }
                }
                if let (Some(o), Some(s)) = (off, size) {
                    out.push((o, s));
                }
            }
        }
    }
    // Ausrichtung aus CMT1 (ein vollständiges TIFF)
    let cmt = cr3_cmt(f, file_len);
    if let Some((_, start, end)) = cmt.iter().find(|c| &c.0 == b"CMT1") {
        let mut h = [0u8; 8];
        if read_at(f, *start, &mut h).ok() == Some(8)
            && let Some(le) = tiff_header(&h)
        {
            let mut t = Tiff { f, le, base: *start, file_len: *end, seen: HashSet::new() };
            let first = t.u32(h[4..8].try_into().unwrap()) as u64;
            if let Some((entries, _)) = t.ifd(*start + first) {
                return entries.iter().find(|e| e.tag == 0x0112).map(|e| t.value(e) as u16).unwrap_or(0);
            }
        }
    }
    0
}

// ---------------------------------------------------------------------------
// EXIF
// ---------------------------------------------------------------------------

/// So viel vom Dateianfang reicht bei TIFF-RAWs fast immer für die EXIF-Daten.
const EXIF_PREFIX: u64 = 2 * 1024 * 1024;

/// Hat ein EXIF-Block das Nötigste (Kamera oder Aufnahmedatum)?
fn useful(e: &exif::Exif) -> bool {
    e.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY).is_some() || e.get_field(exif::Tag::Model, exif::In::PRIMARY).is_some()
}

/// Liest TIFF-Daten tolerant (abgeschnittene Felder werden übersprungen).
fn parse_tiff(mut data: Vec<u8>) -> Option<exif::Exif> {
    // ORF/RW2: eigene Kennung statt 42 – für den Parser auf 42 setzen
    let le = tiff_header(&data)?;
    data[2..4].copy_from_slice(&if le { 42u16.to_le_bytes() } else { 42u16.to_be_bytes() });
    match exif::Reader::new().continue_on_error(true).read_raw(data) {
        Ok(e) => Some(e),
        Err(e) => e.distill_partial_result(|_| {}).ok(),
    }
}

/// EXIF-Daten einer RAW-Datei. `None`, wenn kein bekanntes RAW-Format oder keine EXIF-Daten.
pub fn exif(path: &Path) -> Option<exif::Exif> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut head = [0u8; 16];
    let n = read_at(&mut f, 0, &mut head).ok()?;
    let head = &head[..n];
    let found = if tiff_header(head).is_some() {
        f.seek(SeekFrom::Start(0)).ok()?;
        let mut data = Vec::new();
        (&mut f).take(EXIF_PREFIX).read_to_end(&mut data).ok()?;
        match parse_tiff(data) {
            Some(e) if useful(&e) => Some(e),
            // IFDs am Dateiende (manche DNG): doch die ganze Datei
            _ if file_len > EXIF_PREFIX && file_len <= 512 * 1024 * 1024 => std::fs::read(path).ok().and_then(parse_tiff),
            other => other,
        }
    } else if is_cr3(head) {
        cr3_exif(&mut f, file_len)
    } else if head.starts_with(b"FUJIFILMCCD-RAW") {
        None
    } else {
        return None;
    };
    let has_iso = |e: &exif::Exif| e.get_field(exif::Tag::PhotographicSensitivity, exif::In::PRIMARY).is_some();
    if found.as_ref().is_some_and(|e| useful(e) && has_iso(e)) {
        return found;
    }
    // Sonst: EXIF des eingebetteten JPEG (RAF; RW2 hat die ISO nur dort), wenn es mehr enthält
    let jpeg = read_preview_head(path, 512 * 1024).and_then(|j| exif::Reader::new().read_from_container(&mut Cursor::new(j)).ok());
    match (found, jpeg) {
        (Some(f), Some(j)) => Some(if useful(&j) && (has_iso(&j) || !useful(&f)) { j } else { f }),
        (f, j) => f.or(j),
    }
}

/// CR3: CMT1 (IFD0), CMT2 (EXIF-IFD) und CMT4 (GPS) sind je ein eigenes TIFF. Sie werden zu
/// einem EXIF-Block zusammengesetzt, damit alle Leser die Felder wie gewohnt finden.
fn cr3_exif(f: &mut File, file_len: u64) -> Option<exif::Exif> {
    let mut fields: Vec<exif::Field> = Vec::new();
    for (typ, start, end) in cr3_cmt(f, file_len) {
        let ctx = match &typ {
            b"CMT1" => exif::Context::Tiff,
            b"CMT2" => exif::Context::Exif,
            b"CMT4" => exif::Context::Gps,
            _ => continue,
        };
        let len = (end - start).min(4 * 1024 * 1024) as usize;
        let mut data = vec![0u8; len];
        if read_at(f, start, &mut data).ok()? != len {
            continue;
        }
        let Some(e) = parse_tiff(data) else { continue };
        for fl in e.fields().filter(|fl| fl.ifd_num == exif::In::PRIMARY) {
            let num = fl.tag.number();
            // Zeiger und Herstellerdaten nicht übernehmen
            if matches!(num, 0x8769 | 0x8825 | 0xA005 | 0x927C) {
                continue;
            }
            fields.push(exif::Field { tag: exif::Tag(ctx, num), ifd_num: exif::In::PRIMARY, value: fl.value.clone() });
        }
    }
    if fields.is_empty() {
        return None;
    }
    let mut w = exif::experimental::Writer::new();
    for fl in &fields {
        w.push_field(fl);
    }
    let mut buf = Cursor::new(Vec::new());
    w.write(&mut buf, true).ok()?;
    exif::Reader::new().read_raw(buf.into_inner()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kleines, gültiges Baseline-JPEG (`w`×`h`, einfarbig).
    pub(crate) fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    /// Schreibt ein TIFF-IFD (Little Endian) mit den Einträgen (Tag, Typ, Anzahl, Wert).
    fn ifd(entries: &[(u16, u16, u32, u32)], next: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for &(tag, typ, count, val) in entries {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&typ.to_le_bytes());
            v.extend_from_slice(&count.to_le_bytes());
            v.extend_from_slice(&val.to_le_bytes());
        }
        v.extend_from_slice(&next.to_le_bytes());
        v
    }

    /// Ein repariertes eingebettetes JPEG bekommt beim Speichern die EXIF-Daten der RAW-Datei.
    #[test]
    fn raw_exif_goes_into_jpeg() {
        let d = std::env::temp_dir().join(format!("fotocore-rawexif-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        let p = d.join("DSC_0001.NEF");
        std::fs::write(&p, fake_nef(&jpeg(160, 120), &jpeg(600, 400))).unwrap();
        let out = with_raw_exif(jpeg(64, 48), &p);
        let j = d.join("DSC_0001_bearbeitet.jpg");
        std::fs::write(&j, &out).unwrap();
        let m = crate::meta::read(&j, false);
        assert_eq!(m.make, "NIKON CORPORATION");
        assert_eq!(m.taken.unwrap().to_string(), "2025-07-14 10:11:12");
        assert_eq!(jpeg_orientation(&out), Some(6));
        // das Bild selbst bleibt lesbar
        assert!(image::load_from_memory(&out).is_ok());
        // ohne RAW-EXIF unverändert
        let plain = jpeg(8, 8);
        assert_eq!(with_raw_exif(plain.clone(), &d.join("fehlt.NEF")), plain);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Minimales NEF: IFD0 (Make, Model, Ausrichtung 6, kleines Vorschaubild, SubIFD, EXIF-IFD),
    /// SubIFD mit großem JPEG (JpgFromRaw) und EXIF-IFD mit Aufnahmedatum.
    pub(crate) fn fake_nef(small: &[u8], big: &[u8]) -> Vec<u8> {
        let mut f = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        // Platz für IFD0 (8 Einträge), SubIFD (2), EXIF-IFD (2), Zeichenketten, dann die JPEGs
        let ifd0_at = 8u32;
        let ifd0_len = 2 + 8 * 12 + 4;
        let sub_at = ifd0_at + ifd0_len;
        let sub_len = 2 + 2 * 12 + 4;
        let exif_at = sub_at + sub_len;
        let exif_len = 2 + 2 * 12 + 4;
        let strings_at = exif_at + exif_len;
        let make = b"NIKON CORPORATION\0";
        let model = b"NIKON Z 6\0\0";
        let date = b"2025:07:14 10:11:12\0";
        let make_at = strings_at;
        let model_at = make_at + make.len() as u32;
        let date_at = model_at + model.len() as u32;
        let small_at = date_at + date.len() as u32;
        let big_at = small_at + small.len() as u32;
        f.extend(ifd(
            &[
                (0x010F, 2, make.len() as u32, make_at),
                (0x0110, 2, model.len() as u32, model_at),
                (0x0112, 3, 1, 6),
                (0x014A, 4, 1, sub_at),
                (0x0201, 4, 1, small_at),
                (0x0202, 4, 1, small.len() as u32),
                (0x8769, 4, 1, exif_at),
                (0x9999, 3, 1, 0),
            ],
            0,
        ));
        f.extend(ifd(&[(0x0201, 4, 1, big_at), (0x0202, 4, 1, big.len() as u32)], 0));
        f.extend(ifd(&[(0x9003, 2, date.len() as u32, date_at), (0x8827, 3, 1, 400)], 0));
        f.extend_from_slice(make);
        f.extend_from_slice(model);
        f.extend_from_slice(date);
        f.extend_from_slice(small);
        f.extend_from_slice(big);
        f
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore_raw_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn nef_largest_preview_rotated_and_exif() {
        let d = tmp("nef");
        let p = d.join("DSC_0001.NEF");
        std::fs::write(&p, fake_nef(&jpeg(160, 120), &jpeg(600, 400))).unwrap();
        let e = find_preview(&p).unwrap();
        assert_eq!((e.width, e.height, e.orientation), (600, 400, 6));
        let bytes = read_preview(&p).unwrap().unwrap();
        assert_eq!(jpeg_orientation(&bytes), Some(6));
        let img = crate::preview::decode_jpeg(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (400, 600), "nach Ausrichtung 6 hochkant");
        let ex = exif(&p).unwrap();
        assert_eq!(crate::meta::field_text(&ex, exif::Tag::Model), "NIKON Z 6");
        let m = crate::meta::read(&p, false);
        assert_eq!(m.make, "NIKON CORPORATION");
        assert_eq!(m.source, "EXIF");
        assert_eq!(m.taken.unwrap().to_string(), "2025-07-14 10:11:12");
        assert_eq!(m.iso, "400");
        // Über die allgemeine Vorschau-Schnittstelle
        assert!(crate::preview::source_jpeg(&p).unwrap().is_some());
        let (_, screen) = crate::preview::render(&p).unwrap().unwrap();
        assert_eq!((screen.width(), screen.height()), (400, 600));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn orf_and_rw2_headers() {
        let d = tmp("orf");
        let mut orf = fake_nef(&jpeg(160, 120), &jpeg(320, 240));
        orf[2..4].copy_from_slice(b"RO");
        let p = d.join("P1.ORF");
        std::fs::write(&p, &orf).unwrap();
        assert_eq!(find_preview(&p).unwrap().width, 320);
        assert_eq!(crate::meta::read(&p, false).make, "NIKON CORPORATION");

        // RW2: JpgFromRaw (0x2E) als UNDEFINED, Kennung 0x55
        let big = jpeg(480, 320);
        let mut rw2 = vec![b'I', b'I', 0x55, 0, 8, 0, 0, 0];
        let data_at = 8 + 2 + 2 * 12 + 4;
        rw2.extend(ifd(&[(0x002E, 7, big.len() as u32, data_at), (0x0112, 3, 1, 8)], 0));
        rw2.extend_from_slice(&big);
        let p = d.join("P2.RW2");
        std::fs::write(&p, &rw2).unwrap();
        let e = find_preview(&p).unwrap();
        assert_eq!((e.width, e.orientation), (480, 8));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lossless_and_garbage_ignored() {
        let d = tmp("dng");
        // DNG-artig: Streifen mit „verlustfreiem“ JPEG (SOF3) wird nicht als Vorschau genommen
        let mut lossless = vec![0xFF, 0xD8, 0xFF, 0xC3, 0, 11, 8, 0, 16, 0, 16, 1, 0, 0, 0];
        lossless.resize(300, 0);
        let mut f = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        let at = 8 + 2 + 3 * 12 + 4;
        f.extend(ifd(&[(0x0103, 3, 1, 7), (0x0111, 4, 1, at), (0x0117, 4, 1, lossless.len() as u32)], 0));
        f.extend_from_slice(&lossless);
        let p = d.join("x.DNG");
        std::fs::write(&p, &f).unwrap();
        assert!(find_preview(&p).is_none());
        assert!(crate::preview::source_jpeg(&p).unwrap().is_none());
        // Kaputte Offsets: kein Absturz
        let p = d.join("y.NEF");
        std::fs::write(&p, [b'I', b'I', 42, 0, 0xFF, 0xFF, 0xFF, 0x7F]).unwrap();
        assert!(find_preview(&p).is_none());
        assert!(exif(&p).is_none_or(|e| !useful(&e)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn olympus_makernote_preview() {
        let d = tmp("olymp");
        let big = jpeg(400, 300);
        // Herstellerdaten: "OLYMPUS\0II\x03\0" + IFD (0x2020 → CameraSettings) – Offsets relativ dazu
        let mut mn = b"OLYMPUS\0II\x03\0".to_vec();
        let cs_rel = 12 + 2 + 12 + 4;
        mn.extend(ifd(&[(0x2020, 13, 1, cs_rel)], 0));
        let jpeg_rel = cs_rel + 2 + 2 * 12 + 4;
        mn.extend(ifd(&[(0x0101, 4, 1, jpeg_rel), (0x0102, 4, 1, big.len() as u32)], 0));
        mn.extend_from_slice(&big);
        let mut f = vec![b'I', b'I', b'R', b'O', 8, 0, 0, 0];
        let exif_at = 8 + 2 + 12 + 4;
        let mn_at = exif_at + 2 + 12 + 4;
        f.extend(ifd(&[(0x8769, 4, 1, exif_at)], 0));
        f.extend(ifd(&[(0x927C, 7, mn.len() as u32, mn_at)], 0));
        f.extend_from_slice(&mn);
        let p = d.join("P3.ORF");
        std::fs::write(&p, &f).unwrap();
        assert_eq!(find_preview(&p).map(|e| (e.width, e.height)), Some((400, 300)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// ISO-BMFF-Kasten
    fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(typ);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn cr3_preview_and_exif() {
        let d = tmp("cr3");
        // CMT1: TIFF mit Make/Model/Ausrichtung; CMT2: TIFF mit Aufnahmedatum (als IFD0!)
        let tiff = |entries: &[(u16, u16, u32, u32)], strings: &[u8]| {
            let mut t = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
            t.extend(ifd(entries, 0));
            t.extend_from_slice(strings);
            t
        };
        let s_at = 8 + 2 + 3 * 12 + 4;
        let cmt1 = tiff(&[(0x010F, 2, 6, s_at), (0x0110, 2, 10, s_at + 6), (0x0112, 3, 1, 3)], b"Canon\0Canon R6\0\0");
        let s_at2 = 8 + 2 + 2 * 12 + 4;
        let cmt2 = tiff(&[(0x9003, 2, 20, s_at2), (0x8827, 3, 1, 800)], b"2024:05:06 07:08:09\0");
        let mut canon = UUID_CANON.to_vec();
        canon.extend(bx(b"CMT1", &cmt1));
        canon.extend(bx(b"CMT2", &cmt2));
        let small = jpeg(200, 150);
        let big = jpeg(640, 480);

        // Datei zusammensetzen: ftyp, moov(uuid canon, trak/mdia/minf/stbl(stsz, co64)), uuid prvw, mdat
        let ftyp = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        let build = |big_off: u64| {
            let mut stsz = vec![0u8; 4];
            stsz.extend_from_slice(&(big.len() as u32).to_be_bytes());
            stsz.extend_from_slice(&1u32.to_be_bytes());
            let mut co64 = vec![0u8; 4];
            co64.extend_from_slice(&1u32.to_be_bytes());
            co64.extend_from_slice(&big_off.to_be_bytes());
            let stbl = bx(b"stbl", &[bx(b"stsz", &stsz), bx(b"co64", &co64)].concat());
            let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &stbl)));
            let moov = bx(b"moov", &[bx(b"uuid", &canon), trak].concat());
            let mut prvw_body = vec![0u8; 16];
            prvw_body.extend_from_slice(&small);
            let mut pu = UUID_PREVIEW.to_vec();
            pu.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
            pu.extend(bx(b"PRVW", &prvw_body));
            [ftyp.clone(), moov, bx(b"uuid", &pu)].concat()
        };
        let head_len = build(0).len() as u64 + 8;
        let mut file = build(head_len);
        file.extend(bx(b"mdat", &big));
        let p = d.join("IMG_0001.CR3");
        std::fs::write(&p, &file).unwrap();
        let e = find_preview(&p).unwrap();
        assert_eq!((e.width, e.height, e.orientation), (640, 480, 3));
        let m = crate::meta::read(&p, false);
        assert_eq!((m.make.as_str(), m.model.as_str(), m.iso.as_str()), ("Canon", "Canon R6", "800"));
        assert_eq!(m.taken.unwrap().to_string(), "2024-05-06 07:08:09");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn orientation_segment_replaces_exif() {
        let j = jpeg(32, 16);
        assert_eq!(jpeg_orientation(&j), None);
        let r = with_orientation(j.clone(), 8);
        assert_eq!(jpeg_orientation(&r), Some(8));
        // zweimal: bleibt bei einem Segment
        let r2 = with_orientation(r.clone(), 6);
        assert_eq!(jpeg_orientation(&r2), Some(6));
        assert_eq!(r2.windows(6).filter(|w| w == b"Exif\0\0").count(), 1);
        assert_eq!(with_orientation(j.clone(), 1), j);
        let img = crate::preview::decode_jpeg(&r2).unwrap();
        assert_eq!((img.width(), img.height()), (16, 32));
    }
}
