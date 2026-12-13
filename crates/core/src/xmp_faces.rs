//! Gesichtsregionen in XMP-Sidecars (MWG Regions, wie Lightroom Classic und digiKam).
//!
//! Format (Metadata Working Group 2.0, „Image Region Metadata“):
//!
//! ```xml
//! <mwg-rs:Regions rdf:parseType="Resource">
//!  <mwg-rs:AppliedToDimensions stDim:w="6240" stDim:h="4160" stDim:unit="pixel"/>
//!  <mwg-rs:RegionList>
//!   <rdf:Bag>
//!    <rdf:li>
//!     <rdf:Description mwg-rs:Name="Erika" mwg-rs:Type="Face">
//!      <mwg-rs:Area stArea:x="0.52" stArea:y="0.31" stArea:w="0.08" stArea:h="0.12" stArea:unit="normalized"/>
//!     </rdf:Description>
//!    </rdf:li>
//!   </rdf:Bag>
//!  </mwg-rs:RegionList>
//! </mwg-rs:Regions>
//! ```
//!
//! * `stArea:x/y` ist die **Mitte** der Region, alles normiert auf das **gespeicherte**
//!   (ungedrehte) Bild – die EXIF-Orientierung wird laut MWG-Spezifikation nicht angewandt.
//!   Die Datenbank hält Rahmen auf dem gedrehten Bild (links oben); umgerechnet wird hier.
//! * Personennamen kommen zusätzlich als Stichwort in `dc:subject` und als
//!   `Personen|Name` in `lr:hierarchicalSubject` (vorhandene `digiKam:TagsList` bekommt
//!   `Personen/Name`), dazu die zusätzlichen Stichwörter der Person.
//! * Zusammenführen wie in [`crate::xmp`]: Der XML-Strom wird durchgereicht, nur
//!   `mwg-rs:Regions` und die Stichwort-Listen werden ersetzt; Bewertungen,
//!   Entwicklungseinstellungen usw. bleiben unverändert.
//! * Andere Regionen (Fokus, Haustiere, unbenannte Gesichter ohne Überschneidung) bleiben
//!   erhalten (Name, Typ und Fläche).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::{BytesStart, BytesText, Event};
use quick_xml::reader::NsReader;
use quick_xml::Writer;
use rusqlite::params;

use crate::faces::{self, FaceBox, PERSON_ROOT, XMP_SCAN_MODEL};
use crate::library::Library;
use crate::xmp::{self, bound, is_rdf, prop_of, raw_attributes, scan, strip_bom, write_list, ListPlan, Prop, EMPTY_PACKET, NS_DC, NS_DIGIKAM, NS_LR, NS_RDF};

pub const NS_MWGRS: &str = "http://www.metadataworkinggroup.com/schemas/regions/";
pub const NS_STAREA: &str = "http://ns.adobe.com/xmp/sType/Area#";
pub const NS_STDIM: &str = "http://ns.adobe.com/xap/1.0/sType/Dimensions#";

/// Eine Region, Mitte + Größe normiert auf das gespeicherte (ungedrehte) Bild.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub name: String,
    /// `Face`, `Pet`, `Focus`, `BarCode` …
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Region {
    pub fn is_named_face(&self) -> bool {
        self.kind.eq_ignore_ascii_case("Face") && !self.name.trim().is_empty()
    }
    fn as_box(&self) -> FaceBox {
        FaceBox { x: (self.x - self.w / 2.0) as f32, y: (self.y - self.h / 2.0) as f32, w: self.w as f32, h: self.h as f32 }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegionInfo {
    /// `mwg-rs:AppliedToDimensions` (Breite, Höhe in Pixeln)
    pub dims: Option<(u32, u32)>,
    pub regions: Vec<Region>,
}

impl RegionInfo {
    pub fn face_names(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for r in self.regions.iter().filter(|r| r.is_named_face()) {
            if !v.iter().any(|n| n.eq_ignore_ascii_case(r.name.trim())) {
                v.push(r.name.trim().to_string());
            }
        }
        v
    }
}

// ---------------------------------------------------------------------------
// Orientierung
// ---------------------------------------------------------------------------

/// Punkt im gespeicherten Bild (u, v) → Punkt im gedrehten Bild (EXIF-Orientierung 1–8).
fn stored_to_display_pt(u: f64, v: f64, o: u16) -> (f64, f64) {
    match o {
        2 => (1.0 - u, v),
        3 => (1.0 - u, 1.0 - v),
        4 => (u, 1.0 - v),
        5 => (v, u),
        6 => (1.0 - v, u),
        7 => (1.0 - v, 1.0 - u),
        8 => (v, 1.0 - u),
        _ => (u, v),
    }
}

fn display_to_stored_pt(x: f64, y: f64, o: u16) -> (f64, f64) {
    match o {
        6 => (y, 1.0 - x),
        8 => (1.0 - y, x),
        _ => stored_to_display_pt(x, y, o), // alle anderen sind selbstinvers
    }
}

/// MWG-Fläche (Mitte, gespeichertes Bild) → Rahmen der Datenbank (links oben, gedrehtes Bild).
pub fn area_to_box(x: f64, y: f64, w: f64, h: f64, orientation: u16) -> FaceBox {
    let (cx, cy) = stored_to_display_pt(x, y, orientation);
    let (bw, bh) = if (5..=8).contains(&orientation) { (h, w) } else { (w, h) };
    FaceBox { x: (cx - bw / 2.0) as f32, y: (cy - bh / 2.0) as f32, w: bw as f32, h: bh as f32 }
}

/// Rahmen der Datenbank → MWG-Fläche (x, y, w, h).
pub fn box_to_area(b: &FaceBox, orientation: u16) -> (f64, f64, f64, f64) {
    let (cx, cy) = b.center();
    let (x, y) = display_to_stored_pt(cx as f64, cy as f64, orientation);
    let (w, h) = if (5..=8).contains(&orientation) { (b.h as f64, b.w as f64) } else { (b.w as f64, b.h as f64) };
    (x, y, w, h)
}

/// Abmessungen (gespeichert, ungedreht) und EXIF-Orientierung einer JPG- bzw. RAF-Datei.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub orientation: u16,
}

pub fn image_geometry(path: &Path) -> Option<Geometry> {
    use image::ImageDecoder;
    if crate::preview::is_png(path) {
        let (width, height) = image::image_dimensions(path).ok()?;
        return Some(Geometry { width, height, orientation: 1 });
    }
    let bytes = crate::preview::source_jpeg(path).ok()??;
    let dec = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&bytes)).ok()?;
    let (width, height) = dec.dimensions();
    let head = &bytes[..bytes.len().min(512 * 1024)];
    let orientation = exif::Reader::new()
        .read_from_container(&mut Cursor::new(head))
        .ok()
        .and_then(|e| e.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)))
        .unwrap_or(1) as u16;
    Some(Geometry { width, height, orientation })
}

/// Orientierung, auf die sich die Regionen beziehen: Passen `AppliedToDimensions` nur zum
/// gedrehten Bild (manche Programme halten sich nicht an die Spezifikation), gelten die
/// Regionen als bereits gedreht.
fn effective_orientation(dims: Option<(u32, u32)>, g: Option<Geometry>) -> u16 {
    let Some(g) = g else { return 1 };
    if let Some((dw, dh)) = dims
        && (5..=8).contains(&g.orientation)
        && dw > 0
        && dh > 0
        && g.width != g.height
    {
        let stored_landscape = g.width > g.height;
        let dims_landscape = dw > dh;
        if stored_landscape != dims_landscape {
            return 1;
        }
    }
    g.orientation
}

// ---------------------------------------------------------------------------
// Lesen
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Node {
    ns: String,
    local: String,
    attrs: Vec<(String, String, String)>,
    kids: Vec<Node>,
    text: String,
}

impl Node {
    fn is(&self, ns: &str, local: &str) -> bool {
        self.ns == ns && self.local == local
    }
    /// Eigenschaft als Attribut, Kindelement oder in einem eingeschobenen `rdf:Description`.
    fn prop(&self, ns: &str, local: &str) -> Option<String> {
        if let Some(a) = self.attrs.iter().find(|a| a.0 == ns && a.1 == local) {
            return Some(a.2.trim().to_string());
        }
        if let Some(k) = self.kids.iter().find(|k| k.is(ns, local)) {
            return Some(k.text.trim().to_string());
        }
        self.kids.iter().filter(|k| k.is(NS_RDF, "Description")).find_map(|k| k.prop(ns, local))
    }
    fn child(&self, ns: &str, local: &str) -> Option<&Node> {
        self.kids
            .iter()
            .find(|k| k.is(ns, local))
            .or_else(|| self.kids.iter().filter(|k| k.is(NS_RDF, "Description")).find_map(|k| k.child(ns, local)))
    }
}

fn num(s: Option<String>) -> Option<f64> {
    s.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())
}

fn interpret(n: &Node, out: &mut RegionInfo) {
    if let Some(d) = n.child(NS_MWGRS, "AppliedToDimensions") {
        let w = num(d.prop(NS_STDIM, "w"));
        let h = num(d.prop(NS_STDIM, "h"));
        if let (Some(w), Some(h)) = (w, h) {
            out.dims = Some((w.round() as u32, h.round() as u32));
        }
    }
    let Some(list) = n.child(NS_MWGRS, "RegionList") else { return };
    for container in list.kids.iter().filter(|k| k.ns == NS_RDF && (k.local == "Bag" || k.local == "Seq")) {
        for li in container.kids.iter().filter(|k| k.is(NS_RDF, "li")) {
            let Some(area) = li.child(NS_MWGRS, "Area") else { continue };
            let (Some(x), Some(y), Some(w), Some(h)) = (
                num(area.prop(NS_STAREA, "x")),
                num(area.prop(NS_STAREA, "y")),
                num(area.prop(NS_STAREA, "w")),
                num(area.prop(NS_STAREA, "h")),
            ) else {
                continue;
            };
            out.regions.push(Region {
                name: li.prop(NS_MWGRS, "Name").unwrap_or_default(),
                kind: li.prop(NS_MWGRS, "Type").unwrap_or_default(),
                x,
                y,
                w,
                h,
            });
        }
    }
}

/// Liest die MWG-Regionen eines XMP-Pakets (alle `rdf:Description` oberster Ebene).
pub fn read_regions(xml: &str) -> Result<RegionInfo> {
    let mut r = NsReader::from_str(strip_bom(xml));
    let mut out = RegionInfo::default();
    let mut depth = 0usize;
    let mut rdf_child: Option<usize> = None;
    let mut in_desc = 0usize;
    let mut stack: Vec<Node> = Vec::new();
    loop {
        let ev = r.read_event().map_err(|e| anyhow!("XMP ungültig: {e}"))?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                let (res, local) = r.resolver().resolve_element(e.name());
                let local = local.as_ref().to_string();
                let ns = bound(&res).unwrap_or_default();
                let capture = !stack.is_empty() || (in_desc > 0 && in_desc == depth && ns == NS_MWGRS && local == "Regions");
                if capture {
                    let mut node = Node { ns, local, ..Default::default() };
                    for a in e.attributes().flatten() {
                        let (ares, alocal) = r.resolver().resolve_attribute(a.key);
                        let Some(ans) = bound(&ares) else { continue };
                        let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|c| c.to_string()).unwrap_or_default();
                        node.attrs.push((ans, alocal.as_ref().to_string(), val));
                    }
                    if empty {
                        match stack.last_mut() {
                            Some(p) => p.kids.push(node),
                            None => interpret(&node, &mut out),
                        }
                    } else {
                        stack.push(node);
                    }
                } else {
                    if is_rdf(&res, &local, "RDF") && !empty {
                        rdf_child = Some(depth + 1);
                    }
                    if is_rdf(&res, &local, "Description") && rdf_child == Some(depth) && !empty {
                        in_desc = depth + 1;
                    }
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::Text(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(g) => {
                if let Some(n) = stack.last_mut() {
                    n.text.push_str(&xmp::decode_ref(&g));
                }
            }
            Event::End(_) => {
                if let Some(n) = stack.pop() {
                    match stack.last_mut() {
                        Some(p) => p.kids.push(n),
                        None => interpret(&n, &mut out),
                    }
                }
                depth = depth.saturating_sub(1);
                if in_desc > depth {
                    in_desc = 0;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Schreiben / Zusammenführen
// ---------------------------------------------------------------------------

/// Stichwort-Änderungen für Personen.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeywordEdit {
    /// Personen auf dem Foto (→ `dc:subject` und `Personen|Name`)
    pub persons: Vec<String>,
    /// Zusätzliche Stichwörter dieser Personen
    pub extra: Vec<String>,
    /// Zu entfernende Stichwörter (frühere Personen und ihre Stichwörter), sofern nicht
    /// weiterhin gewünscht. Namen aus den bisherigen Regionen kommen automatisch dazu.
    pub remove: Vec<String>,
}

fn has(v: &[String], s: &str) -> bool {
    v.iter().any(|x| x.trim().eq_ignore_ascii_case(s.trim()))
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !has(v, s) {
        v.push(s.trim().to_string());
    }
}

/// Neue Inhalte der drei Stichwort-Listen (rein).
fn plan_lists(subjects: &[String], hier: &[String], tags: &[String], kw: &KeywordEdit) -> [(Vec<String>, bool); 3] {
    let keep: Vec<String> = kw.persons.iter().chain(&kw.extra).cloned().collect();
    let removed = |s: &str| has(&kw.remove, s) && !has(&keep, s);
    let person_leaf = |s: &str, sep: char| s.strip_prefix(PERSON_ROOT).and_then(|r| r.strip_prefix(sep)).map(|r| r.to_string());

    let mut subj: Vec<String> = subjects.iter().filter(|s| !removed(s)).cloned().collect();
    for k in kw.persons.iter().chain(&kw.extra) {
        push_unique(&mut subj, k);
    }

    let mut h: Vec<String> = hier
        .iter()
        .filter(|s| match person_leaf(s, '|') {
            Some(name) => !(removed(&name) || (has(&kw.remove, &name) && !has(&kw.persons, &name))),
            None => !removed(s),
        })
        .cloned()
        .collect();
    for p in &kw.persons {
        push_unique(&mut h, &format!("{PERSON_ROOT}|{}", p.trim()));
    }
    for k in &kw.extra {
        push_unique(&mut h, k);
    }

    // digiKam:TagsList nur pflegen, wenn vorhanden
    let mut t: Vec<String> = Vec::new();
    if !tags.is_empty() {
        t = tags
            .iter()
            .filter(|s| match person_leaf(s, '/') {
                Some(name) => !(removed(&name) || (has(&kw.remove, &name) && !has(&kw.persons, &name))),
                None => !removed(s),
            })
            .cloned()
            .collect();
        for p in &kw.persons {
            push_unique(&mut t, &format!("{PERSON_ROOT}/{}", p.trim()));
        }
        for k in &kw.extra {
            push_unique(&mut t, k);
        }
    }
    [(subj.clone(), subj != subjects), (h.clone(), h != hier), (t.clone(), t != tags)]
}

fn fmt_num(v: f64) -> String {
    let s = format!("{:.6}", v.clamp(0.0, 1.0));
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".to_string() } else { s.to_string() }
}

fn regions_xml(pm: &str, pa: &str, pd: &str, rdf: &str, info: &RegionInfo, depth: usize) -> String {
    let rp = if rdf.is_empty() { String::new() } else { format!("{rdf}:") };
    let i = |d: usize| format!("\n{}", " ".repeat(depth + d));
    let esc = |s: &str| quick_xml::escape::escape(s).to_string();
    let mut s = String::new();
    s.push_str(&format!("{}<{pm}:Regions {rp}parseType=\"Resource\">", i(0)));
    if let Some((w, h)) = info.dims {
        s.push_str(&format!("{}<{pm}:AppliedToDimensions {pd}:w=\"{w}\" {pd}:h=\"{h}\" {pd}:unit=\"pixel\"/>", i(1)));
    }
    s.push_str(&format!("{}<{pm}:RegionList>{}<{rp}Bag>", i(1), i(2)));
    for r in &info.regions {
        s.push_str(&format!("{}<{rp}li>{}<{rp}Description", i(3), i(4)));
        if !r.name.trim().is_empty() {
            s.push_str(&format!(" {pm}:Name=\"{}\"", esc(r.name.trim())));
        }
        let kind = if r.kind.is_empty() { "Face" } else { r.kind.as_str() };
        s.push_str(&format!(" {pm}:Type=\"{}\">", esc(kind)));
        s.push_str(&format!(
            "{}<{pm}:Area {pa}:x=\"{}\" {pa}:y=\"{}\" {pa}:w=\"{}\" {pa}:h=\"{}\" {pa}:unit=\"normalized\"/>",
            i(5),
            fmt_num(r.x),
            fmt_num(r.y),
            fmt_num(r.w),
            fmt_num(r.h)
        ));
        s.push_str(&format!("{}</{rp}Description>{}</{rp}li>", i(4), i(3)));
    }
    s.push_str(&format!("{}</{rp}Bag>{}</{pm}:RegionList>{}</{pm}:Regions>", i(2), i(1), i(0)));
    s
}

/// Führt Gesichtsregionen und Personen-Stichwörter in ein XMP-Paket ein (oder in ein leeres).
///
/// `faces` sind die benannten Gesichter des Fotos (ersetzen alle bisher benannten
/// Gesichtsregionen); andere Regionen bleiben, sofern sie kein neues Gesicht überdecken.
/// `dims` = `AppliedToDimensions` (sonst bleiben die bisherigen).
pub fn merge_faces(existing: Option<&str>, faces: &[Region], dims: Option<(u32, u32)>, kw: &KeywordEdit) -> Result<String> {
    let xml = strip_bom(existing.unwrap_or(EMPTY_PACKET));
    let found = scan(xml)?;
    let old = read_regions(xml)?;

    // Regionen: neue Gesichter + erhaltene fremde Regionen
    let mut info = RegionInfo { dims: dims.or(old.dims), regions: faces.to_vec() };
    for r in &old.regions {
        if r.is_named_face() {
            continue;
        }
        let b = r.as_box();
        if r.kind.eq_ignore_ascii_case("Face") && faces.iter().any(|f| f.as_box().iou(&b) >= 0.3) {
            continue;
        }
        info.regions.push(r.clone());
    }
    let had_regions = !old.regions.is_empty() || xml.contains("Regions");
    let want_regions = !info.regions.is_empty();

    let mut kw = kw.clone();
    for n in old.face_names() {
        push_unique(&mut kw.remove, &n);
    }
    let [(subj, subj_ch), (hier, hier_ch), (tags, tags_ch)] = plan_lists(&found.subjects, &found.hier, &found.tags_list, &kw);
    let mk = |prop, ns, local, kind, items: Vec<String>, changed, old: &[String]| ListPlan { prop, ns, local, kind, items, changed, exists: !old.is_empty(), done: false };
    let mut lists = [
        mk(Prop::Subject, NS_DC, "subject", "Bag", subj, subj_ch, &found.subjects),
        mk(Prop::Hier, NS_LR, "hierarchicalSubject", "Bag", hier, hier_ch, &found.hier),
        mk(Prop::TagsList, NS_DIGIKAM, "TagsList", "Seq", tags, tags_ch, &found.tags_list),
    ];
    if !want_regions && !had_regions && lists.iter().all(|l| !l.changed) {
        return Ok(existing.map(|s| s.to_string()).unwrap_or_else(|| EMPTY_PACKET.to_string()));
    }

    let mut r = NsReader::from_str(xml);
    let mut w = Writer::new(Vec::with_capacity(xml.len() + 2048));
    let mut depth = 0usize;
    let mut desc_seen = false;
    let mut first_desc_depth: Option<usize> = None;
    let mut cur_desc: Option<usize> = None;
    let mut rdf_child: Option<usize> = None;
    let mut skip_until: Option<usize> = None;
    let mut pending_ws: Option<BytesText<'static>> = None;
    let mut rdf_prefix = String::from("rdf");
    let mut prefix_for: Vec<(&str, String)> = Vec::new();

    macro_rules! flush {
        () => {
            if let Some(t) = pending_ws.take() {
                w.write_event(Event::Text(t))?;
            }
        };
    }
    let list_name = |prefixes: &[(&str, String)], l: &ListPlan| {
        let pf = prefixes.iter().find(|(n, _)| *n == l.ns).map(|(_, p)| p.clone()).unwrap_or_default();
        format!("{pf}:{}", l.local)
    };
    let pf = |prefixes: &[(&str, String)], ns: &str| prefixes.iter().find(|(n, _)| *n == ns).map(|(_, p)| p.clone()).unwrap_or_default();

    loop {
        let ev = r.read_event().map_err(|e| anyhow!("XMP ungültig: {e}"))?;
        if let Some(d) = skip_until {
            match &ev {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth -= 1;
                    if depth < d {
                        skip_until = None;
                    }
                }
                Event::Eof => bail!("XMP unvollständig"),
                _ => {}
            }
            continue;
        }
        if let Event::Text(t) = &ev
            && t.xml10_content().trim().is_empty()
        {
            flush!();
            pending_ws = Some(t.clone().into_owned());
            continue;
        }
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                let (res, local) = r.resolver().resolve_element(e.name());
                let local = local.as_ref().to_string();
                if is_rdf(&res, &local, "RDF") && !empty {
                    rdf_child = Some(depth + 1);
                }
                if is_rdf(&res, &local, "Description") && rdf_child == Some(depth) {
                    flush!();
                    rdf_prefix = e.name().prefix().map(|p| p.as_ref().to_string()).unwrap_or_default();
                    let first = !desc_seen;
                    desc_seen = true;
                    let name = e.name().as_ref().to_string();
                    let start = if first {
                        let mut content = name.clone();
                        let mut sep = " ".to_string();
                        for (ws, key, text) in raw_attributes(e.attributes_raw()) {
                            content.push_str(ws);
                            content.push_str(text);
                            if ws.contains('\n') && !key.starts_with("xmlns") {
                                sep = ws.to_string();
                            }
                        }
                        let mut own: Vec<(String, String)> = Vec::new();
                        for a in e.attributes().flatten() {
                            if let Some(p) = a.key.as_ref().strip_prefix("xmlns:") {
                                own.push((
                                    p.to_string(),
                                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|c| c.to_string()).unwrap_or_default(),
                                ));
                            }
                        }
                        for (ns, pref) in [(NS_DC, "dc"), (NS_LR, "lr"), (NS_DIGIKAM, "digiKam"), (NS_MWGRS, "mwg-rs"), (NS_STAREA, "stArea"), (NS_STDIM, "stDim")] {
                            let needed = match ns {
                                NS_DC => lists[0].changed && !lists[0].exists,
                                NS_LR => lists[1].changed && !lists[1].exists,
                                NS_DIGIKAM => false,
                                _ => want_regions,
                            };
                            let prefix = match own.iter().find(|(_, u)| u == ns) {
                                Some((p, _)) => p.clone(),
                                None if needed => {
                                    let mut p = pref.to_string();
                                    let mut n = 1;
                                    while own.iter().any(|(q, _)| *q == p) {
                                        p = format!("{pref}{n}");
                                        n += 1;
                                    }
                                    content.push_str(&sep);
                                    content.push_str(&format!("xmlns:{p}=\"{ns}\""));
                                    own.push((p.clone(), ns.to_string()));
                                    p
                                }
                                None => pref.to_string(),
                            };
                            prefix_for.push((ns, prefix));
                        }
                        BytesStart::from_content(content, name.len())
                    } else {
                        e.clone().into_owned()
                    };
                    if first && empty {
                        let pending = lists.iter().any(|l| l.changed && !l.items.is_empty()) || want_regions;
                        if !pending {
                            w.write_event(Event::Empty(start))?;
                        } else {
                            w.write_event(Event::Start(start))?;
                            for l in lists.iter_mut().filter(|l| l.changed && !l.items.is_empty()) {
                                write_list(&mut w, l, &list_name(&prefix_for, l), &rdf_prefix, depth + 1, true)?;
                                l.done = true;
                            }
                            if want_regions {
                                let s = regions_xml(&pf(&prefix_for, NS_MWGRS), &pf(&prefix_for, NS_STAREA), &pf(&prefix_for, NS_STDIM), &rdf_prefix, &info, depth + 1);
                                w.write_event(Event::Text(BytesText::from_escaped(s)))?;
                            }
                            w.write_event(Event::Text(BytesText::from_escaped(format!("\n{}", " ".repeat(depth)))))?;
                            w.write_event(Event::End(quick_xml::events::BytesEnd::new(name)))?;
                        }
                    } else if empty {
                        w.write_event(Event::Empty(start))?;
                    } else {
                        w.write_event(Event::Start(start))?;
                        depth += 1;
                        cur_desc = Some(depth);
                        if first {
                            first_desc_depth = Some(depth);
                        }
                    }
                    continue;
                }
                if cur_desc == Some(depth) {
                    let ns = bound(&res);
                    // alte Regionen entfernen (werden im ersten Description neu geschrieben)
                    if ns.as_deref() == Some(NS_MWGRS) && local == "Regions" {
                        pending_ws = None;
                        if !empty {
                            depth += 1;
                            skip_until = Some(depth);
                        }
                        continue;
                    }
                    let prop = ns.and_then(|ns| prop_of(&ns, &local)).filter(|p| matches!(p, Prop::Subject | Prop::Hier | Prop::TagsList));
                    if let Some(p) = prop {
                        let l = lists.iter_mut().find(|l| l.prop == p).expect("Liste");
                        if !l.changed {
                            flush!();
                            w.write_event(ev.borrow())?;
                            if !empty {
                                depth += 1;
                            }
                            continue;
                        }
                        if !l.done && !l.items.is_empty() {
                            flush!();
                            write_list(&mut w, l, e.name().as_ref(), &rdf_prefix, depth, false)?;
                        } else {
                            pending_ws = None;
                        }
                        l.done = true;
                        if !empty {
                            depth += 1;
                            skip_until = Some(depth);
                        }
                        continue;
                    }
                }
                flush!();
                w.write_event(ev.borrow())?;
                if !empty {
                    depth += 1;
                }
            }
            Event::End(_) => {
                if first_desc_depth == Some(depth) {
                    for l in lists.iter_mut().filter(|l| l.changed && !l.done && !l.exists && !l.items.is_empty()) {
                        write_list(&mut w, l, &list_name(&prefix_for, l), &rdf_prefix, depth, true)?;
                        l.done = true;
                    }
                    if want_regions {
                        let s = regions_xml(&pf(&prefix_for, NS_MWGRS), &pf(&prefix_for, NS_STAREA), &pf(&prefix_for, NS_STDIM), &rdf_prefix, &info, depth);
                        w.write_event(Event::Text(BytesText::from_escaped(s)))?;
                    }
                    first_desc_depth = None;
                }
                if cur_desc == Some(depth) {
                    cur_desc = None;
                }
                flush!();
                w.write_event(ev.borrow())?;
                depth = depth.saturating_sub(1);
            }
            Event::Eof => {
                flush!();
                break;
            }
            other => {
                flush!();
                w.write_event(other)?;
            }
        }
    }
    if !desc_seen {
        bail!("XMP ohne rdf:Description");
    }
    let out = String::from_utf8(w.into_inner()).context("XMP-Ausgabe")?;
    // Probe: wieder einlesbar, gleiche Regionen
    let check = read_regions(&out)?;
    if check.regions.len() != info.regions.len() || check.face_names() != info.face_names() {
        bail!("XMP-Zusammenführung der Gesichter fehlerhaft");
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Aufnahmen: Einlesen und Schreiben (Datenbank + Sidecars)
// ---------------------------------------------------------------------------

/// Dateien einer Aufnahme laut Library.
#[derive(Debug, Clone)]
pub struct GroupFiles {
    pub folder: PathBuf,
    pub stem: String,
    pub exts: Vec<String>,
    /// JPG bevorzugt, sonst RAW (Bezug für Abmessungen und Orientierung)
    pub rep: Option<PathBuf>,
}

pub fn group_files(lib: &Library, folder: &Path, stem: &str) -> Result<GroupFiles> {
    let mut st = lib.conn.prepare("SELECT path, ext, kind FROM files WHERE folder = ?1 AND stem = ?2")?;
    let rows = st.query_map(params![folder.to_string_lossy(), stem], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut g = GroupFiles { folder: folder.to_path_buf(), stem: stem.to_string(), exts: Vec::new(), rep: None };
    let mut rank = 0;
    for row in rows {
        let (p, ext, kind) = row?;
        g.exts.push(ext);
        let rk = match kind.as_str() {
            "jpeg" | "png" => 2,
            "raw" => 1,
            _ => 0,
        };
        if rk > rank {
            rank = rk;
            g.rep = Some(PathBuf::from(p));
        }
    }
    Ok(g)
}

/// Liest benannte Gesichtsregionen aus der neuesten Sidecar einer Aufnahme ein (nur wenn sie
/// sich seit dem letzten Einlesen geändert hat, außer `force`): Personen werden angelegt,
/// passende Gesichter bestätigt bzw. neu eingetragen (Quelle `xmp`).
/// Gibt die Zahl zugeordneter Gesichter zurück.
pub fn import_group(lib: &Library, g: &GroupFiles, force: bool) -> Result<usize> {
    if faces::is_excluded(lib, &g.folder)? {
        return Ok(0);
    }
    let Some((side, mt)) = crate::rating::newest_sidecar(&g.folder, &g.stem, &g.exts) else { return Ok(0) };
    if !force && faces::is_scanned(lib, &side, mt, XMP_SCAN_MODEL)? {
        return Ok(0);
    }
    let text = std::fs::read_to_string(&side).with_context(|| format!("{} lesen", side.display()))?;
    let info = match read_regions(&text) {
        Ok(i) => i,
        Err(e) => {
            log::warn!("{}: {e:#}", side.display());
            faces::record_scan(&lib.conn, &side, mt, XMP_SCAN_MODEL, 0)?;
            return Ok(0);
        }
    };
    let named: Vec<&Region> = info.regions.iter().filter(|r| r.is_named_face()).collect();
    if named.is_empty() {
        faces::record_scan(&lib.conn, &side, mt, XMP_SCAN_MODEL, 0)?;
        return Ok(0);
    }
    let geom = g.rep.as_deref().and_then(image_geometry);
    let o = effective_orientation(info.dims, geom);
    let existing = faces::faces_of_group_raw(lib, &g.folder, &g.stem)?;
    let rep = g.rep.clone().unwrap_or_else(|| g.folder.join(&g.stem));
    let mut used = std::collections::HashSet::new();
    let mut count = 0;
    let tx = lib.conn.unchecked_transaction()?;
    for reg in named {
        let bx = area_to_box(reg.x, reg.y, reg.w, reg.h, o).clamped();
        let hit = existing
            .iter()
            .filter(|f| !used.contains(&f.id))
            .map(|f| (f, f.bx.iou(&bx)))
            .filter(|(_, iou)| *iou >= faces::SAME_FACE_IOU)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        // Gesicht hat schon eine Person dieses Namens (gleichnamige Personen möglich): behalten
        let same = hit.and_then(|(f, _)| f.person_id.filter(|_| f.state == faces::STATE_CONFIRMED)).filter(|p| {
            faces::person_name(lib, *p).ok().flatten().is_some_and(|n| n.eq_ignore_ascii_case(reg.name.trim()))
        });
        let pid = match same.map(Ok).or_else(|| faces::person_by_name_any(lib, &reg.name).transpose()) {
            Some(p) => p?,
            None => faces::get_or_create_person(lib, &reg.name)?,
        };
        match hit {
            Some((f, _)) => {
                used.insert(f.id);
                if f.person_id != Some(pid) || f.state != faces::STATE_CONFIRMED {
                    tx.execute(
                        "UPDATE faces SET person_id = ?2, state = 'confirmed', suggested_id = NULL, suggested_score = NULL WHERE id = ?1",
                        params![f.id, pid],
                    )?;
                    count += 1;
                }
            }
            None => {
                tx.execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, person_id, state, source)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, 'confirmed', 'xmp')",
                    params![rep.to_string_lossy(), g.folder.to_string_lossy(), g.stem, bx.x as f64, bx.y as f64, bx.w as f64, bx.h as f64, pid],
                )?;
                count += 1;
            }
        }
    }
    faces::record_scan(&tx, &side, mt, XMP_SCAN_MODEL, count)?;
    tx.commit()?;
    Ok(count)
}

/// Schreibt die bestätigten Gesichter einer Aufnahme in ihre Sidecars (`<stem>.xmp` und
/// vorhandene `<stem>.<ext>.xmp`) und gleicht die Tabelle `keywords` ab.
/// `extra_remove`: zusätzlich zu entfernende Stichwörter (z. B. alte Stichwörter einer Person).
pub fn write_group(lib: &Library, folder: &Path, stem: &str, extra_remove: &[String]) -> Result<()> {
    write_group_with(lib, folder, stem, extra_remove, false)
}

/// Entfernt aus den vorhandenen Sidecars einer Aufnahme alle benannten Gesichtsregionen samt
/// Personen-Stichwörtern (und den zusätzlichen Stichwörtern dieser Personen) – für „Gesichts-
/// erkennung ausschalten, Gesichter löschen“. Andere Regionen, Bewertungen und Stichwörter
/// bleiben; neue Sidecars entstehen nicht. Liest vorher nichts ein und vermerkt nichts als
/// untersucht.
pub fn strip_group(lib: &Library, folder: &Path, stem: &str) -> Result<()> {
    write_group_with(lib, folder, stem, &[], true)
}

fn write_group_with(lib: &Library, folder: &Path, stem: &str, extra_remove: &[String], strip: bool) -> Result<()> {
    // Gesichtserkennung aus und Regionen behalten: Sidecars nie anfassen (die Library kennt die
    // Gesichter dort nicht mehr und würde sie sonst entfernen)
    if !strip && faces::is_excluded(lib, folder)? {
        return Ok(());
    }
    let g = group_files(lib, folder, stem)?;
    let _lock = xmp::sidecar_lock();
    if !strip && let Err(e) = import_group(lib, &g, false) {
        log::warn!("{}: Regionen einlesen: {e:#}", folder.join(stem).display());
    }
    // bestätigte Gesichter mit Personen
    let rows: Vec<(String, String, FaceBox)> = if strip {
        Vec::new()
    } else {
        let mut st = lib.conn.prepare(
            "SELECT p.name, p.keywords, f.x, f.y, f.w, f.h FROM faces f JOIN persons p ON p.id = f.person_id
             WHERE f.folder = ?1 AND f.stem = ?2 AND +f.state = 'confirmed' ORDER BY f.x",
        )?;
        let rows = st.query_map(params![folder.to_string_lossy(), stem], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                FaceBox { x: r.get::<_, f64>(2)? as f32, y: r.get::<_, f64>(3)? as f32, w: r.get::<_, f64>(4)? as f32, h: r.get::<_, f64>(5)? as f32 },
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let existing = xmp::existing_sidecars(folder, stem, &g.exts);
    if rows.is_empty() && existing.is_empty() {
        return Ok(());
    }
    let geom = g.rep.as_deref().and_then(image_geometry);
    let o = geom.map_or(1, |g| g.orientation);
    let dims = geom.map(|g| (g.width, g.height));
    let mut kw = KeywordEdit::default();
    let mut regions = Vec::new();
    for (name, kws, bx) in &rows {
        let (x, y, w, h) = box_to_area(bx, o);
        regions.push(Region { name: name.clone(), kind: "Face".into(), x, y, w, h });
        push_unique(&mut kw.persons, name);
        for k in faces::split_keywords(kws) {
            if !has(&kw.persons, &k) {
                push_unique(&mut kw.extra, &k);
            }
        }
    }
    kw.extra.retain(|k| !has(&kw.persons, k));
    for k in extra_remove {
        push_unique(&mut kw.remove, k);
    }
    // Stichwörter von Personen, die bisher auf dem Foto waren
    if let Some((side, _)) = crate::rating::newest_sidecar(folder, stem, &g.exts)
        && let Ok(text) = std::fs::read_to_string(&side)
        && let Ok(old) = read_regions(&text)
    {
        for n in old.face_names() {
            push_unique(&mut kw.remove, &n);
            if let Ok(Some(pid)) = faces::person_by_name_any(lib, &n) {
                let kws: String = lib.conn.query_row("SELECT keywords FROM persons WHERE id = ?1", [pid], |r| r.get(0)).unwrap_or_default();
                for k in faces::split_keywords(&kws) {
                    push_unique(&mut kw.remove, &k);
                }
            }
        }
    }
    // `<stem>.xmp`, vorhandene `<stem>.<ext>.xmp` und für Greycard `<stem>.<RAW>.xmp`
    let targets = xmp::write_targets(folder, stem, &g.exts, crate::rating::greycard_setting());
    for p in &targets {
        let current = match std::fs::read(p) {
            Ok(b) => Some(String::from_utf8(b).with_context(|| format!("{} ist kein UTF-8", p.display()))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("{} lesen", p.display())),
        };
        let base = match &current {
            Some(c) => c.clone(),
            None => {
                if rows.is_empty() {
                    continue;
                }
                // Neue <stem>.xmp: Bewertung einer vorhandenen Sidecar übernehmen, damit sie
                // als neueste Sidecar nichts verliert; ohne Sidecar keine Bewertung eintragen.
                match crate::rating::read(folder, stem, &g.exts) {
                    Some(labels) => xmp::merge(None, &labels, &xmp::now_string())?,
                    None => EMPTY_PACKET.to_string(),
                }
            }
        };
        let out = merge_faces(Some(&base), &regions, dims, &kw).with_context(|| format!("{} zusammenführen", p.display()))?;
        if current.as_deref() != Some(out.as_str()) {
            xmp::atomic_write(p, out.as_bytes())?;
            log::info!("{}: {} Gesicht(er)", p.display(), regions.len());
        }
    }
    // Eigene Änderung nicht wieder als fremde einlesen; Stichwort-Tabelle abgleichen
    let tx = lib.conn.unchecked_transaction()?;
    for p in targets.iter().filter(|_| !strip) {
        if let Ok(md) = std::fs::metadata(p) {
            let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
            faces::record_scan(&tx, p, mt, XMP_SCAN_MODEL, rows.len())?;
        }
    }
    store_keywords(&tx, &g)?;
    tx.commit()?;
    Ok(())
}

/// Tabelle `keywords` einer Aufnahme aus der neuesten Sidecar neu füllen.
/// Merkt sich die mtime der Sidecar, damit der Stichwort-Abgleich sie nicht erneut liest.
pub fn store_keywords(conn: &rusqlite::Connection, g: &GroupFiles) -> Result<()> {
    let (kws, mt) = match crate::keywords::read_group(&g.folder, &g.stem, &g.exts) {
        Ok(r) => (r.keywords, r.mtime),
        Err(_) => (Vec::new(), -1),
    };
    crate::keywords::store(conn, &g.folder.to_string_lossy(), &g.stem, &kws, mt)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHTROOM: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 7.0">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
    xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#"
    xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:lr="http://ns.adobe.com/lightroom/1.0/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   xmp:Rating="3"
   crs:Exposure2012="+0.50">
   <mwg-rs:Regions rdf:parseType="Resource">
    <mwg-rs:AppliedToDimensions stDim:h="4160" stDim:unit="pixel" stDim:w="6240"/>
    <mwg-rs:RegionList>
     <rdf:Bag>
      <rdf:li>
       <rdf:Description mwg-rs:Name="Erika" mwg-rs:Type="Face">
        <mwg-rs:Area stArea:h="0.1" stArea:unit="normalized" stArea:w="0.05" stArea:x="0.3" stArea:y="0.4"/>
       </rdf:Description>
      </rdf:li>
      <rdf:li>
       <rdf:Description mwg-rs:Type="Focus">
        <mwg-rs:Area stArea:h="0.02" stArea:unit="normalized" stArea:w="0.02" stArea:x="0.5" stArea:y="0.5"/>
       </rdf:Description>
      </rdf:li>
     </rdf:Bag>
    </mwg-rs:RegionList>
   </mwg-rs:Regions>
   <dc:subject>
    <rdf:Bag>
     <rdf:li>Erika</rdf:li>
     <rdf:li>Urlaub</rdf:li>
    </rdf:Bag>
   </dc:subject>
   <lr:hierarchicalSubject>
    <rdf:Bag>
     <rdf:li>Personen|Erika</rdf:li>
     <rdf:li>Orte|Wien</rdf:li>
    </rdf:Bag>
   </lr:hierarchicalSubject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

    /// digiKam: Element-Form mit rdf:parseType="Resource" überall.
    const DIGIKAM: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
<mwg-rs:Regions rdf:parseType="Resource">
 <mwg-rs:AppliedToDimensions rdf:parseType="Resource"><stDim:w>4000</stDim:w><stDim:h>3000</stDim:h><stDim:unit>pixel</stDim:unit></mwg-rs:AppliedToDimensions>
 <mwg-rs:RegionList><rdf:Bag>
  <rdf:li rdf:parseType="Resource"><mwg-rs:Name>Mum &amp; Dad</mwg-rs:Name><mwg-rs:Type>Face</mwg-rs:Type>
   <mwg-rs:Area rdf:parseType="Resource"><stArea:x>0.25</stArea:x><stArea:y>0.5</stArea:y><stArea:w>0.1</stArea:w><stArea:h>0.2</stArea:h><stArea:unit>normalized</stArea:unit></mwg-rs:Area></rdf:li>
 </rdf:Bag></mwg-rs:RegionList>
</mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;

    #[test]
    fn reads_lightroom_and_digikam_regions() {
        let i = read_regions(LIGHTROOM).unwrap();
        assert_eq!(i.dims, Some((6240, 4160)));
        assert_eq!(i.regions.len(), 2);
        assert_eq!(i.regions[0], Region { name: "Erika".into(), kind: "Face".into(), x: 0.3, y: 0.4, w: 0.05, h: 0.1 });
        assert_eq!(i.face_names(), ["Erika"]);
        let d = read_regions(DIGIKAM).unwrap();
        assert_eq!(d.dims, Some((4000, 3000)));
        assert_eq!(d.regions, vec![Region { name: "Mum & Dad".into(), kind: "Face".into(), x: 0.25, y: 0.5, w: 0.1, h: 0.2 }]);
        assert!(read_regions(crate::xmp::EMPTY_PACKET).unwrap().regions.is_empty());
    }

    #[test]
    fn orientation_roundtrip() {
        let b = FaceBox { x: 0.1, y: 0.2, w: 0.3, h: 0.15 };
        for o in 1..=8u16 {
            let (x, y, w, h) = box_to_area(&b, o);
            let back = area_to_box(x, y, w, h, o);
            assert!((back.x - b.x).abs() < 1e-5 && (back.y - b.y).abs() < 1e-5 && (back.w - b.w).abs() < 1e-5 && (back.h - b.h).abs() < 1e-5, "{o}: {back:?}");
        }
        // Orientierung 6 (90° im Uhrzeigersinn): oben links im gespeicherten Bild → oben rechts
        let d = area_to_box(0.1, 0.1, 0.2, 0.1, 6);
        assert!((d.x - 0.85).abs() < 1e-5 && d.y.abs() < 1e-5 && (d.w - 0.1).abs() < 1e-5 && (d.h - 0.2).abs() < 1e-5, "{d:?}");
        // Abmessungen passen nur zum gedrehten Bild → Regionen gelten als gedreht
        let g = Some(Geometry { width: 6000, height: 4000, orientation: 6 });
        assert_eq!(effective_orientation(Some((4000, 6000)), g), 1);
        assert_eq!(effective_orientation(Some((6000, 4000)), g), 6);
        assert_eq!(effective_orientation(None, g), 6);
    }

    #[test]
    fn merge_roundtrip_preserves_everything_else() {
        let ben = Region { name: "Ben".into(), kind: "Face".into(), x: 0.6, y: 0.4, w: 0.05, h: 0.08 };
        let erika = Region { name: "Erika".into(), kind: "Face".into(), x: 0.3, y: 0.4, w: 0.05, h: 0.1 };
        let kw = KeywordEdit { persons: vec!["Erika".into(), "Ben".into()], extra: vec!["Familie".into()], remove: vec![] };
        let out = merge_faces(Some(LIGHTROOM), &[erika.clone(), ben.clone()], Some((6240, 4160)), &kw).unwrap();
        let i = read_regions(&out).unwrap();
        assert_eq!(i.face_names(), ["Erika", "Ben"]);
        assert_eq!(i.regions.len(), 3, "Fokus-Region bleibt: {out}");
        assert!(i.regions.contains(&ben));
        assert_eq!(out.matches("<mwg-rs:Regions").count(), 1);
        assert_eq!(xmp::read_labels(&out).unwrap().rating, 3);
        assert!(out.contains(r#"crs:Exposure2012="+0.50""#));
        let kws = xmp::read_keywords(&out).unwrap();
        for k in ["Erika", "Ben", "Urlaub", "Familie", "Wien"] {
            assert!(kws.iter().any(|x| x == k), "{k} fehlt: {kws:?}");
        }
        assert!(out.contains("<rdf:li>Personen|Ben</rdf:li>"), "{out}");
        assert!(out.contains("<rdf:li>Orte|Wien</rdf:li>"));

        // Ben entfernen, Erika umbenennen
        let anni = Region { name: "Anni".into(), ..erika };
        let kw2 = KeywordEdit { persons: vec!["Anni".into()], extra: vec![], remove: vec!["Familie".into()] };
        let out2 = merge_faces(Some(&out), &[anni], Some((6240, 4160)), &kw2).unwrap();
        let i2 = read_regions(&out2).unwrap();
        assert_eq!(i2.face_names(), ["Anni"]);
        let kws2 = xmp::read_keywords(&out2).unwrap();
        assert!(!kws2.iter().any(|k| k == "Ben" || k == "Erika" || k == "Familie"), "{kws2:?}");
        assert!(kws2.iter().any(|k| k == "Anni") && kws2.iter().any(|k| k == "Urlaub"));
        assert!(!out2.contains("Personen|Erika"));

        // alle Gesichter entfernen: nur die Fokus-Region bleibt
        let out3 = merge_faces(Some(&out2), &[], None, &KeywordEdit::default()).unwrap();
        let i3 = read_regions(&out3).unwrap();
        assert_eq!(i3.regions.len(), 1);
        assert_eq!(i3.dims, Some((6240, 4160)));
        assert!(!xmp::read_keywords(&out3).unwrap().iter().any(|k| k == "Anni"));
    }

    #[test]
    fn merge_into_new_and_rating_sidecar() {
        let r = Region { name: "Lotte & Co".into(), kind: "Face".into(), x: 0.5, y: 0.5, w: 0.1, h: 0.1 };
        let kw = KeywordEdit { persons: vec!["Lotte & Co".into()], ..Default::default() };
        let out = merge_faces(None, std::slice::from_ref(&r), Some((100, 50)), &kw).unwrap();
        assert_eq!(read_regions(&out).unwrap().regions, vec![r.clone()]);
        assert!(out.contains(r#"xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/""#), "{out}");
        assert!(out.contains("Personen|Lotte &amp; Co"));
        // Sidecar von fotoRating (Bewertung als Attribute, leeres Description)
        let labels = xmp::Labels { rating: 4, pick: xmp::Pick::Accepted, to_delete: true };
        let rated = xmp::merge(None, &labels, "2026-12-07T12:00:00+01:00").unwrap();
        let out = merge_faces(Some(&rated), std::slice::from_ref(&r), None, &kw).unwrap();
        assert_eq!(xmp::read_labels(&out).unwrap(), labels);
        assert_eq!(read_regions(&out).unwrap().face_names(), ["Lotte & Co"]);
        // und die Bewertung danach wieder ändern: Regionen bleiben
        let again = xmp::merge(Some(&out), &xmp::Labels { rating: 1, ..labels }, "2026-12-07T12:00:01+01:00").unwrap();
        assert_eq!(read_regions(&again).unwrap().face_names(), ["Lotte & Co"]);
        // nichts zu tun → unverändert
        assert_eq!(merge_faces(Some(&rated), &[], None, &KeywordEdit::default()).unwrap(), rated);
    }

    #[test]
    fn digikam_tagslist_is_maintained() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:digiKam="http://www.digikam.org/ns/1.0/">
<digiKam:TagsList><rdf:Seq><rdf:li>Orte/Wien</rdf:li><rdf:li>Personen/Alt</rdf:li></rdf:Seq></digiKam:TagsList>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let r = Region { name: "Neu".into(), kind: "Face".into(), x: 0.5, y: 0.5, w: 0.1, h: 0.1 };
        let kw = KeywordEdit { persons: vec!["Neu".into()], extra: vec![], remove: vec!["Alt".into()] };
        let out = merge_faces(Some(x), &[r], None, &kw).unwrap();
        assert!(out.contains("<rdf:li>Personen/Neu</rdf:li>"), "{out}");
        assert!(!out.contains("Personen/Alt"));
        assert!(out.contains("Orte/Wien"));
    }

    #[test]
    fn write_and_import_group_on_disk() {
        use crate::meta::Meta;
        let d = std::env::temp_dir().join(format!("fotocore-xmpfaces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        // kleines JPG ohne EXIF (Orientierung 1)
        let img = image::RgbImage::from_pixel(60, 40, image::Rgb([128, 128, 128]));
        img.save(d.join("A.JPG")).unwrap();
        std::fs::write(d.join("A.RAF"), b"x").unwrap();
        // LightCraft-Sidecar mit Bewertung neben dem JPG
        xmp::write_sidecar(&d.join("A.JPG.xmp"), &xmp::Labels { rating: 2, ..Default::default() }).unwrap();
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        for f in ["A.JPG", "A.RAF"] {
            lib.upsert_file(&d.join(f), &Meta::default(), "", None).unwrap();
        }
        let t = faces::scan_targets(&lib, &faces::Scope::All).unwrap();
        faces::store_scan(&lib, &t[0], "m", &[faces::Detected { bx: FaceBox { x: 0.1, y: 0.2, w: 0.2, h: 0.3 }, score: 0.9, embedding: vec![1.0, 0.0], sharpness: None, ..Default::default() }]).unwrap();
        let f = faces::faces_of_group(&lib, &d, "A").unwrap();
        let (pid, _) = faces::name_faces(&lib, &[f[0].id], "Erika").unwrap();
        faces::set_person_keywords(&lib, pid, &["Familie".into()]).unwrap();
        write_group(&lib, &d, "A", &[]).unwrap();
        let main = std::fs::read_to_string(d.join("A.xmp")).unwrap();
        let side = std::fs::read_to_string(d.join("A.JPG.xmp")).unwrap();
        for x in [&main, &side] {
            let i = read_regions(x).unwrap();
            assert_eq!(i.face_names(), ["Erika"]);
            assert_eq!(i.dims, Some((60, 40)));
            assert!((i.regions[0].x - 0.2).abs() < 1e-5 && (i.regions[0].y - 0.35).abs() < 1e-5);
            assert_eq!(xmp::read_labels(x).unwrap().rating, 2, "Bewertung bleibt bzw. wird übernommen");
        }
        let kws: Vec<String> = lib.conn.prepare("SELECT keyword FROM keywords WHERE stem = 'A' ORDER BY keyword").unwrap()
            .query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(kws, ["Erika", "Familie"]);

        // Lightroom benennt in der Sidecar um und fügt ein Gesicht hinzu → Import
        let carl = "<rdf:li><rdf:Description mwg-rs:Name=\"Carl\" mwg-rs:Type=\"Face\"><mwg-rs:Area stArea:x=\"0.8\" stArea:y=\"0.5\" stArea:w=\"0.1\" stArea:h=\"0.1\"/></rdf:Description></rdf:li>";
        let end = main.find("</mwg-rs:RegionList>").unwrap();
        let bag = main[..end].rfind("</rdf:Bag>").unwrap();
        let edited = format!("{}{carl}{}", &main[..bag], &main[bag..]).replace("mwg-rs:Name=\"Erika\"", "mwg-rs:Name=\"Erika B\"");
        assert_ne!(edited, main, "{main}");
        std::fs::write(d.join("A.xmp"), &edited).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(d.join("A.xmp")).unwrap().set_modified(later).unwrap();
        let g = group_files(&lib, &d, "A").unwrap();
        assert_eq!(import_group(&lib, &g, false).unwrap(), 2);
        assert_eq!(import_group(&lib, &g, false).unwrap(), 0, "unverändert → nicht erneut");
        let names: Vec<String> = faces::persons(&lib).unwrap().into_iter().filter(|p| p.faces > 0).map(|p| p.name).collect();
        assert_eq!(names, ["Erika B", "Carl"]);
        let fs = faces::faces_of_group(&lib, &d, "A").unwrap();
        assert_eq!(fs.len(), 2);
        assert!(fs.iter().any(|f| f.source == "xmp" && (f.bx.x - 0.75).abs() < 1e-4));
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn exclude_folder_keep_or_strip() {
        use crate::meta::Meta;
        let d = std::env::temp_dir().join(format!("fotocore-faceoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (aus, sub, an) = (d.join("Urlaub"), d.join("Urlaub").join("Tag2"), d.join("Weihnachtsmarkt"));
        std::fs::create_dir_all(&d).unwrap();
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        let mut pid = 0;
        for dir in [&aus, &sub, &an] {
            std::fs::create_dir_all(dir).unwrap();
            image::RgbImage::from_pixel(60, 40, image::Rgb([128, 128, 128])).save(dir.join("A.JPG")).unwrap();
            xmp::write_sidecar(&dir.join("A.xmp"), &xmp::Labels { rating: 3, ..Default::default() }).unwrap();
            lib.upsert_file(&dir.join("A.JPG"), &Meta::default(), "", None).unwrap();
            let t = faces::scan_targets(&lib, &faces::Scope::Folder { path: dir.clone(), recursive: false }).unwrap();
            faces::store_scan(&lib, &t[0], "m", &[faces::Detected { bx: FaceBox { x: 0.1, y: 0.2, w: 0.2, h: 0.3 }, score: 0.9, embedding: vec![1.0, 0.0], sharpness: None, ..Default::default() }]).unwrap();
            let f = faces::faces_of_group(&lib, dir, "A").unwrap();
            pid = faces::name_faces(&lib, &[f[0].id], "Erika").unwrap().0;
            write_group(&lib, dir, "A", &[]).unwrap();
        }
        assert_eq!(faces::count_in_folder(&lib, &aus).unwrap(), (2, 2));
        assert_eq!(faces::scan_targets(&lib, &faces::Scope::All).unwrap().len(), 3);

        // ausschalten, Sidecars behalten: Library ohne die Gesichter, Scan überspringt den Ordner
        let named = faces::exclude_folder(&lib, &aus).unwrap();
        assert_eq!(named.len(), 2);
        assert_eq!(faces::count_in_folder(&lib, &aus).unwrap(), (0, 0));
        assert_eq!(faces::count_in_folder(&lib, &an).unwrap(), (1, 1), "anderer Ordner bleibt");
        let left: Vec<PathBuf> = faces::scan_targets(&lib, &faces::Scope::All).unwrap().into_iter().map(|t| t.folder).collect();
        assert_eq!(left, [an.clone()]);
        assert!(faces::scan_targets(&lib, &faces::Scope::Folder { path: sub.clone(), recursive: true }).unwrap().is_empty());
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM face_scans WHERE path LIKE '%Urlaub%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "als wäre nie untersucht worden");
        assert_eq!(read_regions(&std::fs::read_to_string(aus.join("A.xmp")).unwrap()).unwrap().face_names(), ["Erika"]);
        assert!(faces::excluded_by(&faces::excluded_folders(&lib).unwrap(), &sub).is_some());
        assert_eq!(faces::persons(&lib).unwrap().iter().find(|p| p.id == pid).map(|p| p.faces), Some(1));
        // Zurückschreiben und Einlesen lassen ausgeschaltete Ordner in Ruhe
        write_group(&lib, &aus, "A", &[]).unwrap();
        assert_eq!(read_regions(&std::fs::read_to_string(aus.join("A.xmp")).unwrap()).unwrap().face_names(), ["Erika"]);
        assert_eq!(import_group(&lib, &group_files(&lib, &aus, "A").unwrap(), true).unwrap(), 0);
        assert!(faces::is_excluded(&lib, &sub).unwrap() && !faces::is_excluded(&lib, &an).unwrap());

        // Gesichter auch aus den Sidecars: Regionen und Namen weg, Bewertung bleibt
        for (folder, stem) in &named {
            strip_group(&lib, folder, stem).unwrap();
        }
        for dir in [&aus, &sub] {
            let x = std::fs::read_to_string(dir.join("A.xmp")).unwrap();
            assert!(read_regions(&x).unwrap().face_names().is_empty(), "{x}");
            assert!(!x.contains("Erika"), "{x}");
            assert_eq!(xmp::read_labels(&x).unwrap().rating, 3);
        }
        assert!(read_regions(&std::fs::read_to_string(an.join("A.xmp")).unwrap()).unwrap().face_names() == ["Erika"]);

        // Unterordner allein lässt sich nicht einschalten, der eingetragene Ordner schon
        assert!(!faces::include_folder(&lib, &sub).unwrap());
        assert!(faces::include_folder(&lib, &aus).unwrap());
        assert_eq!(faces::scan_targets(&lib, &faces::Scope::All).unwrap().len(), 3);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

}
