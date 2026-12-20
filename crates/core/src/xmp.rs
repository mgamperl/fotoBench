//! Bewertungen in XMP-Sidecars (und optional eingebettet in JPG).
//!
//! Format (recherchiert für Lightroom Classic, digiKam 8, DxO PhotoLab 9, LightCraft; siehe
//! `crates/fotorating/XMP.md`):
//!
//! | Bedeutung   | Felder |
//! |-------------|--------|
//! | Sterne 0–5  | `xmp:Rating` |
//! | Pick        | `digiKam:PickLabel=3`, `xmpDM:pick=1`, `xmpDM:good=True`, `lc:flag=pick`, `greycard:Flag=pick` |
//! | Reject      | `digiKam:PickLabel=1`, `xmpDM:pick=-1`, `xmpDM:good=False`, `lc:flag=reject`, `greycard:Flag=reject` (kein `xmp:Rating=-1`: digiKam ignoriert es, DxO zeigt 5 Sterne) |
//! | ohne Flag   | `digiKam:PickLabel=0`, `xmpDM:pick=0`, `xmpDM:good` entfernt, `lc:flag=none`, `greycard:Flag` entfernt |
//! | Merker      | `fotoRating:flag` = zuletzt von uns geschriebenes Flag (`pick`/`reject`/`pending`/`none`) |
//! | zu löschen  | Stichwort `toDelete` in `dc:subject`, `digiKam:TagsList`, `lr:hierarchicalSubject` |
//! | Aufnahmezeit | `exif:DateTimeOriginal` und `photoshop:DateCreated` (wie Lightroom „Aufnahmezeit bearbeiten“) – nur geschrieben, wenn sie geändert wird ([`Extra::taken`]); gelesen von [`read_taken`] |
//! | Kamera, Objektiv | `tiff:Make`, `tiff:Model`, `exifEX:LensModel` und `aux:Lens` (Lightroom) – nur geschrieben, wenn sie geändert werden ([`Extra::fields`]); gelesen von [`read_meta`] |
//! | Titel, Beschreibung, Urheber, Copyright | `dc:title`, `dc:description`, `dc:rights` (`rdf:Alt`, `x-default`) und `dc:creator` (`rdf:Seq`) – nur mit [`Extra::fields`] |
//! | Farbe       | `xmp:Label` (Lightroom-Text `Red`/`Yellow`/`Green`/`Blue`/`Purple`) und `digiKam:ColorLabel` (1/3/4/5/6) – nur geschrieben, wenn sie geändert wird ([`Extra`]) |
//!
//! Sidecar-Name: `<stem>.xmp` – gemeinsam für RAF, JPG und HIF einer Aufnahme
//! (Lightroom, DxO, digiKam mit „kompatibel mit kommerziellen Programmen“).
//! Vorhandene `<stem>.<ext>.xmp` werden mitgepflegt. Neu angelegt wird zusätzlich
//! `<stem>.<RAW>.xmp`, wenn neben dem RAW weitere Bilder desselben Stamms liegen
//! (Greycard liest `<stem>.xmp` dann nicht, siehe [`raw_sidecars`]; abschaltbar mit
//! `greycard_xmp = false` in `fotorating.toml`).
//!
//! Flags lesen: Jedes Programm pflegt nur „sein“ Feld und lässt die anderen veraltet
//! stehen. Der Merker `fotoRating:flag` sagt, was fotoRating zuletzt überall geschrieben
//! hat; ein Feld, das davon abweicht, hat ein anderes Programm seitdem geändert und gilt.
//!
//! Bestehende Dateien werden **zusammengeführt**: Der XML-Strom wird
//! Ereignis für Ereignis durchgereicht; nur die oben genannten Eigenschaften
//! werden entfernt und im ersten `rdf:Description` neu geschrieben. Alles
//! andere (Entwicklungseinstellungen, darktable-Historie, Stichwörter …)
//! bleibt byte-genau erhalten.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use quick_xml::Writer;

pub const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
pub const NS_XMPDM: &str = "http://ns.adobe.com/xmp/1.0/DynamicMedia/";
pub const NS_DIGIKAM: &str = "http://www.digikam.org/ns/1.0/";
pub const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
pub const NS_LR: &str = "http://ns.adobe.com/lightroom/1.0/";
/// LightCraft speichert Pick/Reject nur hier (`lc:flag` = pick | reject | none).
pub const NS_LC: &str = "http://ns.lightcraft.app/lc/1.0/";
/// Greycard (github.com/jessolmstead/greycard): `greycard:Flag` = pick | reject (fehlt = kein Flag).
pub const NS_GREYCARD: &str = "https://greycard.org/ns/1.0/";
/// EXIF in XMP (`exif:DateTimeOriginal`).
pub const NS_EXIF: &str = "http://ns.adobe.com/exif/1.0/";
/// Photoshop (`photoshop:DateCreated`).
pub const NS_PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
/// Eigener Namensraum für den Merker `fotoRating:flag`.
/// TIFF (`tiff:Make`, `tiff:Model`).
pub const NS_TIFF: &str = "http://ns.adobe.com/tiff/1.0/";
/// EXIF 2.3 (`exifEX:LensModel`).
pub const NS_EXIFEX: &str = "http://cipa.jp/exif/1.0/";
/// Adobe-Zusatzfelder (`aux:Lens`, so liest Lightroom das Objektiv).
pub const NS_AUX: &str = "http://ns.adobe.com/exif/1.0/aux/";
pub const NS_FOTORATING: &str = "http://ns.fotosync.app/fotorating/1.0/";

/// Stichwort für „zu löschen“.
pub const TO_DELETE: &str = "toDelete";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pick {
    #[default]
    None,
    Rejected,
    /// digiKam „Pending“ – wird nur erhalten, nicht gesetzt.
    Pending,
    Accepted,
}

impl Pick {
    pub fn to_i64(self) -> i64 {
        match self {
            Pick::None => 0,
            Pick::Rejected => 1,
            Pick::Pending => 2,
            Pick::Accepted => 3,
        }
    }
    /// Wert des Merkers `fotoRating:flag`.
    pub fn name(self) -> &'static str {
        match self {
            Pick::None => "none",
            Pick::Rejected => "reject",
            Pick::Pending => "pending",
            Pick::Accepted => "pick",
        }
    }
    fn from_name(s: &str) -> Option<Pick> {
        Some(match s {
            "none" => Pick::None,
            "reject" => Pick::Rejected,
            "pending" => Pick::Pending,
            "pick" => Pick::Accepted,
            _ => return None,
        })
    }
    pub fn from_i64(v: i64) -> Pick {
        match v {
            1 => Pick::Rejected,
            2 => Pick::Pending,
            3 => Pick::Accepted,
            _ => Pick::None,
        }
    }
}

/// Farbmarkierung (Lightroom-Farbbeschriftung). Steht bewusst nicht in [`Labels`]: Wer nur
/// Sterne/Flags schreibt, lässt eine vorhandene Farbe unangetastet; geändert wird sie nur
/// über [`Extra::color`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ColorLabel {
    #[default]
    None,
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

impl ColorLabel {
    /// Alle Farben (ohne „keine“), Reihenfolge wie in Lightroom (Tasten 6–9 für die ersten vier).
    pub const ALL: [ColorLabel; 5] = [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue, ColorLabel::Purple];

    /// Wert in der Library-Spalte `labels.color`.
    pub fn to_i64(self) -> i64 {
        match self {
            ColorLabel::None => 0,
            ColorLabel::Red => 1,
            ColorLabel::Yellow => 2,
            ColorLabel::Green => 3,
            ColorLabel::Blue => 4,
            ColorLabel::Purple => 5,
        }
    }
    pub fn from_i64(v: i64) -> ColorLabel {
        match v {
            1 => ColorLabel::Red,
            2 => ColorLabel::Yellow,
            3 => ColorLabel::Green,
            4 => ColorLabel::Blue,
            5 => ColorLabel::Purple,
            _ => ColorLabel::None,
        }
    }
    /// Text für `xmp:Label` (Lightroom-Standardnamen; auch DxO und digiKam lesen ihn).
    pub fn xmp_name(self) -> Option<&'static str> {
        Some(match self {
            ColorLabel::None => return None,
            ColorLabel::Red => "Red",
            ColorLabel::Yellow => "Yellow",
            ColorLabel::Green => "Green",
            ColorLabel::Blue => "Blue",
            ColorLabel::Purple => "Purple",
        })
    }
    /// Englischer Kurzname (MCP), `none` für keine Farbe.
    pub fn key(self) -> &'static str {
        match self {
            ColorLabel::None => "none",
            ColorLabel::Red => "red",
            ColorLabel::Yellow => "yellow",
            ColorLabel::Green => "green",
            ColorLabel::Blue => "blue",
            ColorLabel::Purple => "purple",
        }
    }
    /// Name für die Oberfläche in der eingestellten Sprache (der Name der Funktion stammt aus
    /// der Zeit vor der englischen Oberfläche; zum Erkennen von Eingaben [`ColorLabel::parse`]).
    pub fn name_de(self) -> &'static str {
        match self {
            ColorLabel::None => crate::tr!("keine Farbe"),
            ColorLabel::Red => crate::tr!("Rot"),
            ColorLabel::Yellow => crate::tr!("Gelb"),
            ColorLabel::Green => crate::tr!("Grün"),
            ColorLabel::Blue => crate::tr!("Blau"),
            ColorLabel::Purple => crate::tr!("Lila"),
        }
    }
    /// `digiKam:ColorLabel` (0 keine, 1 rot, 2 orange, 3 gelb, 4 grün, 5 blau, 6 magenta, 7 grau, 8 schwarz, 9 weiß).
    fn digikam(self) -> i64 {
        match self {
            ColorLabel::None => 0,
            ColorLabel::Red => 1,
            ColorLabel::Yellow => 3,
            ColorLabel::Green => 4,
            ColorLabel::Blue => 5,
            ColorLabel::Purple => 6,
        }
    }
    fn from_digikam(v: i64) -> ColorLabel {
        match v {
            1 => ColorLabel::Red,
            3 => ColorLabel::Yellow,
            4 => ColorLabel::Green,
            5 => ColorLabel::Blue,
            6 => ColorLabel::Purple,
            _ => ColorLabel::None,
        }
    }
    /// Farbe aus einem Namen (englisch wie Lightroom oder deutsch, ohne Groß-/Kleinschreibung).
    /// `None` = unbekannter Text; `Some(ColorLabel::None)` = ausdrücklich keine Farbe.
    pub fn parse(s: &str) -> Option<ColorLabel> {
        Some(match s.trim().to_lowercase().as_str() {
            "" | "none" | "keine" | "keine farbe" | "ohne" => ColorLabel::None,
            "red" | "rot" => ColorLabel::Red,
            "yellow" | "gelb" => ColorLabel::Yellow,
            "green" | "grün" | "gruen" => ColorLabel::Green,
            "blue" | "blau" => ColorLabel::Blue,
            "purple" | "lila" | "violett" | "magenta" => ColorLabel::Purple,
            _ => return None,
        })
    }
    /// Anzeigefarbe (RGB).
    pub fn rgb(self) -> [u8; 3] {
        use crate::theme::{color, label};
        match self {
            ColorLabel::None => color::TEXT_FAINT,
            ColorLabel::Red => label::RED,
            ColorLabel::Yellow => label::YELLOW,
            ColorLabel::Green => label::GREEN,
            ColorLabel::Blue => label::BLUE,
            ColorLabel::Purple => label::PURPLE,
        }
    }
}

/// Zusätzliche Änderungen beim Schreiben, die nicht in [`Labels`] stehen. `None` = unverändert
/// lassen (die Datei behält, was darin steht).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extra {
    /// Farbmarkierung setzen (`Some(ColorLabel::None)` entfernt sie)
    pub color: Option<ColorLabel>,
    /// Stichwörter hinzufügen (`true`) oder entfernen (`false`), der Reihe nach (z. B. `nsfw`;
    /// Umbenennen = alt entfernen, neu hinzufügen)
    pub keywords: Vec<(String, bool)>,
    /// Aufnahmezeit setzen (`JJJJ-MM-TTTHH:MM:SS`, lokale Kamerazeit), z. B. bei falsch
    /// eingestelltem Kamerajahr; die Bilddateien selbst bleiben unverändert
    pub taken: Option<String>,
    /// Weitere Metadaten setzen (leerer Text entfernt das Feld), z. B. „EXIF-Daten ändern“
    pub fields: Vec<(MetaField, String)>,
}

impl Extra {
    pub fn is_empty(&self) -> bool {
        self.color.is_none() && self.keywords.is_empty() && self.taken.is_none() && self.fields.is_empty()
    }

    /// Nur ein Stichwort ändern.
    pub fn keyword(k: &str, add: bool) -> Extra {
        Extra { keywords: vec![(k.to_string(), add)], ..Default::default() }
    }

    /// Neuer Wert für `f` (der letzte Eintrag gilt), `None` = bleibt.
    pub fn field(&self, f: MetaField) -> Option<&str> {
        self.fields.iter().rev().find(|(g, _)| *g == f).map(|(_, v)| v.trim())
    }
}

/// Metadaten, die fotoLib über „EXIF-Daten ändern“ in die Sidecar schreibt. Die Bilddatei
/// bleibt unverändert; gängige Programme (Lightroom, digiKam, DxO) lesen die Werte aus der XMP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaField {
    /// Kamerahersteller (`tiff:Make`)
    Make,
    /// Kameramodell (`tiff:Model`)
    Model,
    /// Objektiv (`exifEX:LensModel`, `aux:Lens`)
    Lens,
    /// Titel (`dc:title`)
    Title,
    /// Beschreibung (`dc:description`)
    Description,
    /// Urheber (`dc:creator`)
    Creator,
    /// Copyright (`dc:rights`)
    Rights,
}

impl MetaField {
    pub const ALL: [MetaField; 7] = [MetaField::Make, MetaField::Model, MetaField::Lens, MetaField::Title, MetaField::Description, MetaField::Creator, MetaField::Rights];
}

/// In einer XMP gefundene Metadaten (fehlende Felder leer).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meta {
    pub make: String,
    pub model: String,
    pub lens: String,
    pub title: String,
    pub description: String,
    pub creator: String,
    pub rights: String,
}

impl Meta {
    pub fn get(&self, f: MetaField) -> &str {
        match f {
            MetaField::Make => &self.make,
            MetaField::Model => &self.model,
            MetaField::Lens => &self.lens,
            MetaField::Title => &self.title,
            MetaField::Description => &self.description,
            MetaField::Creator => &self.creator,
            MetaField::Rights => &self.rights,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Labels {
    /// 0–5 Sterne
    pub rating: u8,
    pub pick: Pick,
    pub to_delete: bool,
}

impl Labels {
    /// Koppelt „zu löschen“ an Reject: Wer eine Aufnahme zum Löschen vormerkt, lehnt sie
    /// damit auch ab (so sehen es auch Programme ohne „zu löschen“, z. B. Lightroom). Wird
    /// sie danach gepickt oder das Reject aufgehoben, fällt die Vormerkung weg. Hebt man nur
    /// die Vormerkung auf, bleibt das Reject stehen. `before` ist der Stand vor der Änderung.
    pub fn coupled(before: Labels, mut after: Labels) -> Labels {
        if after.to_delete && before.to_delete && after.pick != before.pick && after.pick != Pick::Rejected {
            after.to_delete = false;
        }
        if after.to_delete {
            after.pick = Pick::Rejected;
        }
        after
    }
}

static SIDECAR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Sperre für Schreibvorgänge an Sidecars innerhalb des Prozesses (Bewertungen und
/// Gesichter werden in verschiedenen Threads geschrieben).
pub fn sidecar_lock() -> std::sync::MutexGuard<'static, ()> {
    SIDECAR_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// `<ordner>\<stem>.xmp`
pub fn sidecar_path(folder: &Path, stem: &str) -> PathBuf {
    folder.join(format!("{stem}.xmp"))
}

/// `<stem>.<RAW>.xmp` für jedes RAW einer Aufnahme, neben dem weitere Bilder desselben
/// Stamms liegen (RAF + JPG/HIF). Greycard liest `<stem>.xmp` nur, wenn kein anderes
/// Bild den Stamm teilt (sonst nur reine Sterne-/Farb-Dateien von Culling-Programmen);
/// `<stem>.<RAW>.xmp` liest es immer. Auch darktable und digiKam (Standard) lesen diesen Namen.
pub fn raw_sidecars(folder: &Path, stem: &str, exts: &[String]) -> Vec<PathBuf> {
    let is_raw = |e: &String| crate::group::RAW_EXT.iter().any(|r| r.eq_ignore_ascii_case(e));
    let pictures = exts.iter().filter(|e| crate::group::kind_of(Path::new(&format!("x.{e}"))).is_some()).count();
    if pictures < 2 {
        return Vec::new();
    }
    exts.iter().filter(|e| is_raw(e)).map(|e| folder.join(format!("{stem}.{e}.xmp"))).collect()
}

/// Sidecars, in die eine Bewertung geschrieben wird: `<stem>.xmp`, alle vorhandenen
/// `<stem>.<ext>.xmp` und – mit `greycard` – die für Greycard nötigen [`raw_sidecars`].
pub fn write_targets(folder: &Path, stem: &str, exts: &[String], greycard: bool) -> Vec<PathBuf> {
    let mut v = vec![sidecar_path(folder, stem)];
    let extra = if greycard { raw_sidecars(folder, stem, exts) } else { Vec::new() };
    for p in existing_sidecars(folder, stem, exts).into_iter().chain(extra) {
        if !v.iter().any(|q: &PathBuf| q.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
            v.push(p);
        }
    }
    v
}

/// Alle vorhandenen Sidecars einer Gruppe: `<stem>.xmp` und `<stem>.<ext>.xmp`.
pub fn existing_sidecars(folder: &Path, stem: &str, exts: &[String]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let main = sidecar_path(folder, stem);
    if main.is_file() {
        v.push(main);
    }
    for ext in exts {
        let p = folder.join(format!("{stem}.{ext}.xmp"));
        if p.is_file() && !v.iter().any(|q: &PathBuf| q.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
            v.push(p);
        }
    }
    v
}

// ---------------------------------------------------------------------------
// Lesen
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Found {
    rating: Option<i64>,
    pick_label: Option<i64>,
    dm_pick: Option<i64>,
    lc_flag: Option<String>,
    gc_flag: Option<String>,
    own_flag: Option<String>,
    label: Option<String>,
    color_label: Option<i64>,
    date_original: Option<String>,
    date_created: Option<String>,
    make: Option<String>,
    model: Option<String>,
    lens_model: Option<String>,
    aux_lens: Option<String>,
    pub(crate) title: Vec<String>,
    pub(crate) description: Vec<String>,
    pub(crate) creator: Vec<String>,
    pub(crate) rights: Vec<String>,
    pub(crate) subjects: Vec<String>,
    pub(crate) tags_list: Vec<String>,
    pub(crate) hier: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Prop {
    Rating,
    MetadataDate,
    PickLabel,
    DmPick,
    DmGood,
    LcFlag,
    GcFlag,
    OwnFlag,
    /// `xmp:Label` (Farbe) – nur mit [`Extra::color`] verwaltet
    Label,
    /// `digiKam:ColorLabel` – nur mit [`Extra::color`] verwaltet
    ColorLabel,
    Subject,
    TagsList,
    Hier,
    /// `exif:DateTimeOriginal` – nur mit [`Extra::taken`] verwaltet
    DateOriginal,
    /// `photoshop:DateCreated` – nur mit [`Extra::taken`] verwaltet
    DateCreated,
    /// Felder von „EXIF-Daten ändern“ – nur mit [`Extra::fields`] verwaltet
    Make,
    Model,
    LensModel,
    AuxLens,
    Title,
    Description,
    Creator,
    Rights,
}

impl Prop {
    /// Zu welchem Feld von [`MetaField`] gehört die Eigenschaft?
    fn meta_field(self) -> Option<MetaField> {
        Some(match self {
            Prop::Make => MetaField::Make,
            Prop::Model => MetaField::Model,
            Prop::LensModel | Prop::AuxLens => MetaField::Lens,
            Prop::Title => MetaField::Title,
            Prop::Description => MetaField::Description,
            Prop::Creator => MetaField::Creator,
            Prop::Rights => MetaField::Rights,
            _ => return None,
        })
    }
}

pub(crate) fn prop_of(ns: &str, local: &str) -> Option<Prop> {
    Some(match (ns, local) {
        (NS_XMP, "Rating") => Prop::Rating,
        (NS_XMP, "MetadataDate") => Prop::MetadataDate,
        (NS_DIGIKAM, "PickLabel") => Prop::PickLabel,
        (NS_XMPDM, "pick") => Prop::DmPick,
        (NS_XMPDM, "good") => Prop::DmGood,
        (NS_LC, "flag") => Prop::LcFlag,
        (NS_GREYCARD, "Flag") => Prop::GcFlag,
        (NS_FOTORATING, "flag") => Prop::OwnFlag,
        (NS_XMP, "Label") => Prop::Label,
        (NS_DIGIKAM, "ColorLabel") => Prop::ColorLabel,
        (NS_DC, "subject") => Prop::Subject,
        (NS_DIGIKAM, "TagsList") => Prop::TagsList,
        (NS_LR, "hierarchicalSubject") => Prop::Hier,
        (NS_EXIF, "DateTimeOriginal") => Prop::DateOriginal,
        (NS_PHOTOSHOP, "DateCreated") => Prop::DateCreated,
        (NS_TIFF, "Make") => Prop::Make,
        (NS_TIFF, "Model") => Prop::Model,
        (NS_EXIFEX, "LensModel") => Prop::LensModel,
        (NS_AUX, "Lens") => Prop::AuxLens,
        (NS_DC, "title") => Prop::Title,
        (NS_DC, "description") => Prop::Description,
        (NS_DC, "creator") => Prop::Creator,
        (NS_DC, "rights") => Prop::Rights,
        _ => return None,
    })
}

pub(crate) fn bound(r: &ResolveResult) -> Option<String> {
    match r {
        ResolveResult::Bound(ns) => Some(ns.as_ref().to_string()),
        _ => None,
    }
}

pub(crate) fn is_rdf(r: &ResolveResult, local: &str, name: &str) -> bool {
    matches!(r, ResolveResult::Bound(ns) if ns.as_ref() == NS_RDF) && local == name
}

pub(crate) fn decode_ref(name: &str) -> String {
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        n if n.starts_with("#x") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32).map(String::from).unwrap_or_default(),
        n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32).map(String::from).unwrap_or_default(),
        _ => String::new(),
    }
}

pub(crate) fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

pub(crate) fn scan(xml: &str) -> Result<Found> {
    let mut r = NsReader::from_str(strip_bom(xml));
    let mut found = Found::default();
    // Stapel: Ist das Element ein rdf:Description? / welche Eigenschaft wird gerade gelesen?
    let mut in_desc = 0usize;
    let mut rdf_child: Option<usize> = None; // Tiefe der Kinder von rdf:RDF
    let mut prop: Option<(Prop, usize)> = None; // (Eigenschaft, Tiefe)
    let mut depth = 0usize;
    let mut text = String::new();
    loop {
        let ev = r.read_event().map_err(|e| anyhow!("XMP ungültig: {e}"))?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let empty = matches!(ev, Event::Empty(_));
                let (res, local) = r.resolver().resolve_element(e.name());
                let local = local.as_ref().to_string();
                if is_rdf(&res, &local, "RDF") && !empty {
                    rdf_child = Some(depth + 1);
                }
                if is_rdf(&res, &local, "Description") && rdf_child == Some(depth) {
                    if !empty {
                        in_desc = depth + 1;
                    }
                    for a in e.attributes().flatten() {
                        let (ares, alocal) = r.resolver().resolve_attribute(a.key);
                        let Some(ns) = bound(&ares) else { continue };
                        let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|c| c.to_string()).unwrap_or_default();
                        if let Some(p) = prop_of(&ns, alocal.as_ref()) {
                            store_simple(&mut found, p, &val);
                        }
                    }
                } else if in_desc == depth && in_desc > 0 && prop.is_none() {
                    if let Some(ns) = bound(&res) {
                        if let Some(p) = prop_of(&ns, &local) {
                            prop = Some((p, depth + 1));
                            text.clear();
                        }
                    }
                } else if prop.is_some() && is_rdf(&res, &local, "li") {
                    text.clear();
                }
                if !empty {
                    depth += 1;
                }
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::CData(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(g) => text.push_str(&decode_ref(&g)),
            Event::End(ref e) => {
                let (res, local) = r.resolver().resolve_element(e.name());
                if let Some((p, d)) = prop {
                    if is_rdf(&res, local.as_ref(), "li") {
                        let item = text.trim().to_string();
                        match p {
                            Prop::Subject => found.subjects.push(item),
                            Prop::TagsList => found.tags_list.push(item),
                            Prop::Hier => found.hier.push(item),
                            Prop::Title => found.title.push(item),
                            Prop::Description => found.description.push(item),
                            Prop::Creator => found.creator.push(item),
                            Prop::Rights => found.rights.push(item),
                            _ => {}
                        }
                        text.clear();
                    } else if d == depth {
                        store_simple(&mut found, p, text.trim());
                        prop = None;
                    }
                }
                if in_desc == depth {
                    in_desc = 0;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(found)
}

fn store_simple(f: &mut Found, p: Prop, val: &str) {
    let num = val.trim().parse::<f64>().ok().map(|v| v.round() as i64);
    match p {
        Prop::Rating => f.rating = num.or(f.rating),
        Prop::PickLabel => f.pick_label = num.or(f.pick_label),
        Prop::DmPick => f.dm_pick = num.or(f.dm_pick),
        Prop::LcFlag => f.lc_flag = Some(val.trim().to_ascii_lowercase()),
        Prop::GcFlag => f.gc_flag = Some(val.trim().to_ascii_lowercase()),
        Prop::OwnFlag => f.own_flag = Some(val.trim().to_ascii_lowercase()),
        Prop::Label => f.label = Some(val.trim().to_string()),
        Prop::ColorLabel => f.color_label = num.or(f.color_label),
        Prop::DateOriginal => f.date_original = Some(val.trim().to_string()),
        Prop::DateCreated => f.date_created = Some(val.trim().to_string()),
        Prop::Make => f.make = Some(val.trim().to_string()),
        Prop::Model => f.model = Some(val.trim().to_string()),
        Prop::LensModel => f.lens_model = Some(val.trim().to_string()),
        Prop::AuxLens => f.aux_lens = Some(val.trim().to_string()),
        _ => {}
    }
}

/// Was fotoRating für ein Flag in die einzelnen Felder schreibt:
/// (`digiKam:PickLabel`, `xmpDM:pick`, `xmpDM:good`, `lc:flag`, `greycard:Flag`).
fn written(p: Pick) -> (i64, i64, Option<&'static str>, &'static str, Option<&'static str>) {
    match p {
        Pick::Accepted => (3, 1, Some("True"), "pick", Some("pick")),
        Pick::Rejected => (1, -1, Some("False"), "reject", Some("reject")),
        Pick::Pending => (2, 0, None, "none", None),
        Pick::None => (0, 0, None, "none", None),
    }
}

fn pick_of_word(s: &str) -> Pick {
    match s {
        "pick" => Pick::Accepted,
        "reject" => Pick::Rejected,
        _ => Pick::None,
    }
}

fn pick_of_dm(v: i64) -> Pick {
    match v {
        1 => Pick::Accepted,
        -1 => Pick::Rejected,
        _ => Pick::None,
    }
}

fn read_pick(f: &Found, rating: i64) -> Pick {
    // Mit Merker: das erste Feld, das ein anderes Programm seit unserem Schreiben geändert hat.
    if let Some(own) = f.own_flag.as_deref().and_then(Pick::from_name) {
        let (pl, dm, _, lc, gc) = written(own);
        if let Some(v) = f.lc_flag.as_deref().filter(|v| *v != lc) {
            return pick_of_word(v);
        }
        // Greycard entfernt `greycard:Flag`, wenn es das Flag löscht: Fehlen zählt hier.
        if f.gc_flag.as_deref() != gc {
            return f.gc_flag.as_deref().map_or(Pick::None, pick_of_word);
        }
        if let Some(v) = f.pick_label.filter(|v| *v != pl) {
            return Pick::from_i64(v);
        }
        if let Some(v) = f.dm_pick.filter(|v| *v != dm) {
            return pick_of_dm(v);
        }
        if rating < 0 {
            return Pick::Rejected; // wir schreiben nie -1: Greycard/darktable
        }
        return own;
    }
    // Ohne Merker (ältere Dateien, fremde Programme): feste Reihenfolge. `greycard:Flag`
    // zuerst – ältere fotoRating-Dateien haben es nie, also hat es Greycard danach gesetzt.
    // LightCraft lässt beim Speichern die Flags der anderen Programme stehen: `lc:flag` vor dem Rest.
    match (f.gc_flag.as_deref(), f.lc_flag.as_deref(), f.pick_label, f.dm_pick) {
        (Some("pick"), ..) => Pick::Accepted,
        (Some("reject"), ..) => Pick::Rejected,
        (_, Some("pick"), ..) => Pick::Accepted,
        (_, Some("reject"), ..) => Pick::Rejected,
        (_, Some("none"), Some(2), _) => Pick::Pending,
        (_, Some("none"), ..) => Pick::None,
        (_, _, Some(1), _) => Pick::Rejected,
        (_, _, Some(2), _) => Pick::Pending,
        (_, _, Some(3), _) => Pick::Accepted,
        (_, _, _, Some(-1)) => Pick::Rejected,
        (_, _, _, Some(1)) => Pick::Accepted,
        _ if rating < 0 => Pick::Rejected, // xmp:Rating=-1 (z. B. darktable, Greycard)
        _ => Pick::None,
    }
}

/// Liest die Bewertung aus einem XMP-Paket.
pub fn read_labels(xml: &str) -> Result<Labels> {
    let f = scan(xml)?;
    let rating = f.rating.unwrap_or(0);
    let pick = read_pick(&f, rating);
    let has = |v: &[String]| v.iter().any(|s| s.eq_ignore_ascii_case(TO_DELETE));
    Ok(Labels {
        rating: rating.clamp(0, 5) as u8,
        pick,
        to_delete: has(&f.subjects) || has(&f.tags_list) || has(&f.hier),
    })
}

fn color_of(f: &Found) -> ColorLabel {
    // `xmp:Label` (Lightroom, DxO) zuerst; unbekannter Text (eigene Beschriftungssätze) zählt nicht
    if let Some(c) = f.label.as_deref().and_then(ColorLabel::parse) {
        return c;
    }
    f.color_label.map_or(ColorLabel::None, ColorLabel::from_digikam)
}

/// Farbmarkierung eines XMP-Pakets.
pub fn read_color(xml: &str) -> Result<ColorLabel> {
    Ok(color_of(&scan(xml)?))
}

/// Bewertung, Farbe und Stichwörter eines XMP-Pakets (einmal gelesen).
pub fn read_all(xml: &str) -> Result<(Labels, ColorLabel, Vec<String>)> {
    Ok((read_labels(xml)?, read_color(xml)?, read_keywords(xml)?))
}

/// Kamera, Objektiv, Titel usw. aus einem XMP-Paket ([`MetaField`]).
pub fn read_meta(xml: &str) -> Result<Meta> {
    let f = scan(strip_bom(xml))?;
    let first = |v: &[String]| v.iter().find(|s| !s.trim().is_empty()).cloned().unwrap_or_default();
    Ok(Meta {
        make: f.make.unwrap_or_default(),
        model: f.model.unwrap_or_default(),
        lens: f.lens_model.filter(|s| !s.is_empty()).or(f.aux_lens).unwrap_or_default(),
        title: first(&f.title),
        description: first(&f.description),
        // mehrere Urheber wie Lightroom mit „; “ verbunden
        creator: f.creator.iter().filter(|s| !s.trim().is_empty()).cloned().collect::<Vec<_>>().join("; "),
        rights: first(&f.rights),
    })
}

/// Aufnahmezeit aus einem XMP-Paket (`exif:DateTimeOriginal`, sonst `photoshop:DateCreated`)
/// als `JJJJ-MM-TTTHH:MM:SS` in lokaler Kamerazeit (Bruchteile und Zeitzone fallen weg).
/// `None`, wenn keines da ist oder sich nicht lesen lässt; ein reines Datum gilt nicht.
pub fn read_taken(xml: &str) -> Result<Option<String>> {
    let f = scan(xml)?;
    Ok(f.date_original.as_deref().and_then(norm_taken).or_else(|| f.date_created.as_deref().and_then(norm_taken)))
}

/// `2019-05-04T10:11:12.34+02:00`, `2019:05:04 10:11:12`, `2019-05-04T10:11` → `2019-05-04T10:11:12` bzw. `…T10:11:00`.
pub fn norm_taken(s: &str) -> Option<String> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 16 {
        return None;
    }
    let date = s.get(..10)?.replace(':', "-");
    let time = s.get(11..)?;
    let hm = time.get(..5)?;
    let sec = if time.len() >= 8 && time.as_bytes()[5] == b':' { time.get(6..8)? } else { "00" };
    let out = format!("{date}T{hm}:{sec}");
    chrono::NaiveDateTime::parse_from_str(&out, "%Y-%m-%dT%H:%M:%S").ok().map(|_| out)
}

/// Aufnahmezeit mit anderem Jahr, Monat/Tag/Uhrzeit bleiben (29. Februar wird in einem
/// Nicht-Schaltjahr zum 28.). `None` bei ungültiger Zeit oder Jahr außerhalb 1800–2200.
pub fn with_year(taken: &str, year: i32) -> Option<String> {
    use chrono::Datelike;
    if !(1800..=2200).contains(&year) {
        return None;
    }
    let t = chrono::NaiveDateTime::parse_from_str(&norm_taken(taken)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    let d = t.date().with_year(year).or_else(|| t.date().with_day(28).and_then(|d| d.with_year(year)))?;
    Some(d.and_time(t.time()).format("%Y-%m-%dT%H:%M:%S").to_string())
}

/// Aufnahmezeit um `minutes` verschoben (falsch gestellte Kamerauhr); `None` ohne gültige
/// Zeit oder außerhalb 1800–2200.
pub fn shifted(taken: &str, minutes: i64) -> Option<String> {
    let fmt = "%Y-%m-%dT%H:%M:%S";
    let t = chrono::NaiveDateTime::parse_from_str(&norm_taken(taken)?, fmt).ok()?;
    let t = t.checked_add_signed(chrono::Duration::try_minutes(minutes)?)?;
    (1800..=2200).contains(&chrono::Datelike::year(&t)).then(|| t.format(fmt).to_string())
}

/// Stichwörter eines XMP-Pakets: `dc:subject`, `digiKam:TagsList` und
/// `lr:hierarchicalSubject` (jeweils das letzte Glied, `Personen|Erika` → `Erika`),
/// ohne die interne Markierung „zu löschen“. Reihenfolge wie gefunden, ohne Doppelte.
pub fn read_keywords(xml: &str) -> Result<Vec<String>> {
    let f = scan(xml)?;
    let mut out: Vec<String> = Vec::new();
    let leaf = |s: &str| s.rsplit(['|', '/']).next().unwrap_or(s).trim().to_string();
    for k in f.subjects.iter().cloned().chain(f.hier.iter().map(|s| leaf(s))).chain(f.tags_list.iter().map(|s| leaf(s))) {
        let k = k.trim().to_string();
        if k.is_empty() || k.eq_ignore_ascii_case(TO_DELETE) || out.iter().any(|o| o.eq_ignore_ascii_case(&k)) {
            continue;
        }
        out.push(k);
    }
    Ok(out)
}

pub fn read_file(path: &Path) -> Result<Labels> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{} lesen", path.display()))?;
    read_labels(&text)
}

// ---------------------------------------------------------------------------
// Schreiben / Zusammenführen
// ---------------------------------------------------------------------------

/// Leeres XMP-Paket für neue Sidecars.
pub const EMPTY_PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"fotoRating\">\n \
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  \
<rdf:Description\n   rdf:about=\"\"/>\n \
</rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n";

/// Ein bevorzugtes Präfix je Namensraum.
const PREFIXES: &[(&str, &str)] = &[
    (NS_XMP, "xmp"),
    (NS_XMPDM, "xmpDM"),
    (NS_DIGIKAM, "digiKam"),
    (NS_DC, "dc"),
    (NS_LR, "lr"),
    (NS_LC, "lc"),
    (NS_GREYCARD, "greycard"),
    (NS_FOTORATING, "fotoRating"),
];

/// Nur beim Ändern der Aufnahmezeit deklariert (sonst bleiben Sidecars wie bisher).
const DATE_PREFIXES: &[(&str, &str)] = &[(NS_EXIF, "exif"), (NS_PHOTOSHOP, "photoshop")];
/// Nur beim Ändern von Kamera bzw. Objektiv deklariert.
const CAMERA_PREFIXES: &[(&str, &str)] = &[(NS_TIFF, "tiff")];
const LENS_PREFIXES: &[(&str, &str)] = &[(NS_EXIFEX, "exifEX"), (NS_AUX, "aux")];

/// Eine der Stichwort-Listen, die „zu löschen“ tragen.
pub(crate) struct ListPlan {
    pub(crate) prop: Prop,
    pub(crate) ns: &'static str,
    pub(crate) local: &'static str,
    pub(crate) kind: &'static str, // Bag | Seq
    pub(crate) items: Vec<String>,
    /// Muss neu geschrieben werden (Inhalt ändert sich)?
    pub(crate) changed: bool,
    /// War in der Datei schon vorhanden (dann an Ort und Stelle ersetzen)?
    pub(crate) exists: bool,
    pub(crate) done: bool,
}

/// Führt `labels` in ein bestehendes XMP-Paket ein (oder in ein leeres, wenn `None`).
/// `now` ist der Zeitstempel für `xmp:MetadataDate` (ISO 8601 mit Zeitzone).
///
/// Änderungen bleiben minimal: Attribute behalten Reihenfolge und Zeilen,
/// unveränderte Stichwort-Listen bleiben an Ort und Stelle, geänderte werden
/// an ihrer bisherigen Position ersetzt.
pub fn merge(existing: Option<&str>, labels: &Labels, now: &str) -> Result<String> {
    merge_with(existing, labels, &Extra::default(), now)
}

/// Wie [`merge`], ändert zusätzlich Farbe bzw. ein Stichwort ([`Extra`]).
pub fn merge_with(existing: Option<&str>, labels: &Labels, extra: &Extra, now: &str) -> Result<String> {
    let xml = strip_bom(existing.unwrap_or(EMPTY_PACKET));
    let found = scan(xml)?;
    // Farbfelder nur anfassen, wenn die Farbe geändert wird
    let managed = |p: Prop| match p {
        Prop::Label | Prop::ColorLabel => extra.color.is_some(),
        Prop::DateOriginal | Prop::DateCreated => extra.taken.is_some(),
        p => p.meta_field().is_none_or(|f| extra.field(f).is_some()),
    };
    if let Some(t) = &extra.taken
        && norm_taken(t).as_deref() != Some(t.as_str())
    {
        bail!("Aufnahmezeit ungültig: {t}");
    }
    let prop_of = |ns: &str, local: &str| prop_of(ns, local).filter(|p| managed(*p));
    // `toDelete` bleibt der Bewertung vorbehalten
    let kws: Vec<(String, bool)> =
        extra.keywords.iter().map(|(k, add)| (k.trim().to_string(), *add)).filter(|(k, _)| !k.is_empty() && !k.eq_ignore_ascii_case(TO_DELETE)).collect();
    // Stichwort `k` (bei Hierarchien das letzte Glied, `Personen|Erika` → `Erika`)
    let is_kw = |s: &str, k: &str| s.rsplit(['|', '/']).next().unwrap_or(s).trim().eq_ignore_ascii_case(k);

    let plan = |prop, ns, local, kind, old: &[String]| {
        let mut items: Vec<String> = old.iter().filter(|s| !s.eq_ignore_ascii_case(TO_DELETE)).cloned().collect();
        for (k, add) in &kws {
            if !*add {
                items.retain(|s| !is_kw(s, k));
            } else if !items.iter().any(|s| is_kw(s, k)) && (prop == Prop::Subject || !old.is_empty()) {
                // Hinzufügen: immer in `dc:subject`, in die anderen Listen nur, wenn es sie schon gibt
                items.push(k.clone());
            }
        }
        if labels.to_delete {
            items.push(TO_DELETE.to_string());
        }
        let changed = items.as_slice() != old;
        ListPlan { prop, ns, local, kind, items, changed, exists: !old.is_empty(), done: false }
    };
    let mut lists = vec![
        plan(Prop::Subject, NS_DC, "subject", "Bag", &found.subjects),
        plan(Prop::TagsList, NS_DIGIKAM, "TagsList", "Seq", &found.tags_list),
        plan(Prop::Hier, NS_LR, "hierarchicalSubject", "Bag", &found.hier),
    ];
    // Textfelder (Titel usw.): nur wenn sie geändert werden, dann genau ein Eintrag
    for (prop, field, local, kind, old) in [
        (Prop::Title, MetaField::Title, "title", "Alt", &found.title),
        (Prop::Description, MetaField::Description, "description", "Alt", &found.description),
        (Prop::Rights, MetaField::Rights, "rights", "Alt", &found.rights),
        (Prop::Creator, MetaField::Creator, "creator", "Seq", &found.creator),
    ] {
        let Some(v) = extra.field(field) else { continue };
        let items: Vec<String> = if v.is_empty() {
            Vec::new()
        } else if field == MetaField::Creator {
            v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        } else {
            vec![v.to_string()]
        };
        let changed = items.as_slice() != old.as_slice();
        lists.push(ListPlan { prop, ns: NS_DC, local, kind, changed, exists: !old.is_empty(), items, done: false });
    }
    let simple: Vec<(&str, &str, String)> = [
        (NS_TIFF, "Make", MetaField::Make),
        (NS_TIFF, "Model", MetaField::Model),
        (NS_EXIFEX, "LensModel", MetaField::Lens),
        (NS_AUX, "Lens", MetaField::Lens),
    ]
    .into_iter()
    .filter_map(|(ns, local, f)| extra.field(f).filter(|v| !v.is_empty()).map(|v| (ns, local, quick_xml::escape::escape(v).to_string())))
    .collect();

    let (pick_label, dm_pick, dm_good, lc_flag, gc_flag) = written(labels.pick);
    let (pick_label, dm_pick) = (pick_label.to_string(), dm_pick.to_string());
    let rating = labels.rating.min(5).to_string();

    let mut r = NsReader::from_str(xml);
    let mut w = Writer::new(Vec::with_capacity(xml.len() + 1024));
    let mut depth = 0usize;
    let mut desc_seen = false;
    let mut first_desc_depth: Option<usize> = None; // Tiefe der Kinder des ersten Description
    let mut cur_desc: Option<usize> = None; // Tiefe der Kinder des aktuellen Description
    let mut rdf_child: Option<usize> = None; // Tiefe der Kinder von rdf:RDF (Descriptions oberster Ebene)
    let mut skip_until: Option<usize> = None; // verwaltete Eigenschaft im Elementformat überspringen
    let mut pending_ws: Option<BytesText<'static>> = None; // Leerraum vor dem nächsten Element
    let mut rdf_prefix = String::from("rdf");
    let mut prefix_for: Vec<(&str, String)> = Vec::new();

    macro_rules! flush {
        () => {
            if let Some(t) = pending_ws.take() {
                w.write_event(Event::Text(t))?;
            }
        };
    }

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
        if let Event::Text(t) = &ev {
            if t.xml10_content().trim().is_empty() {
                flush!();
                pending_ws = Some(t.clone().into_owned());
                continue;
            }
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
                    // Behaltene Attribute samt vorangehendem Leerraum unverändert übernehmen
                    let mut content = name.clone();
                    let mut sep = " ".to_string();
                    for (ws, key, text) in raw_attributes(e.attributes_raw()) {
                        let (ares, alocal) = r.resolver().resolve_attribute(quick_xml::name::QName(key));
                        if bound(&ares).and_then(|ns| prop_of(&ns, alocal.as_ref())).is_none() {
                            content.push_str(ws);
                            content.push_str(text);
                            if ws.contains('\n') && !key.starts_with("xmlns") {
                                sep = ws.to_string();
                            }
                        }
                    }
                    let mut push = |k: &str, v: &str| {
                        let q = if v.contains('"') { '\'' } else { '"' };
                        content.push_str(&sep);
                        content.push_str(&format!("{k}={q}{v}{q}"));
                    };
                    let mut own_decls: Vec<(String, String)> = Vec::new();
                    for a in e.attributes().flatten() {
                        let key = a.key.as_ref().to_string();
                        if let Some(p) = key.strip_prefix("xmlns:") {
                            own_decls.push((p.to_string(), a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|c| c.to_string()).unwrap_or_default()));
                        }
                    }
                    if first {
                        let dates: &[(&str, &str)] = if extra.taken.is_some() { DATE_PREFIXES } else { &[] };
                        let camera = if extra.field(MetaField::Make).is_some() || extra.field(MetaField::Model).is_some() { CAMERA_PREFIXES } else { &[] };
                        let lens = if extra.field(MetaField::Lens).is_some() { LENS_PREFIXES } else { &[] };
                        for (ns, pref) in PREFIXES.iter().chain(dates).chain(camera).chain(lens) {
                            let prefix = match own_decls.iter().find(|(_, u)| u == ns) {
                                Some((p, _)) => p.clone(),
                                None => {
                                    let mut p = pref.to_string();
                                    let mut n = 1;
                                    while own_decls.iter().any(|(q, _)| *q == p) {
                                        p = format!("{pref}{n}");
                                        n += 1;
                                    }
                                    push(&format!("xmlns:{p}"), ns);
                                    own_decls.push((p.clone(), ns.to_string()));
                                    p
                                }
                            };
                            prefix_for.push((ns, prefix));
                        }
                        let pf = |ns: &str| prefix_for.iter().find(|(n, _)| *n == ns).map(|(_, p)| p.clone()).unwrap_or_default();
                        push(&format!("{}:Rating", pf(NS_XMP)), &rating);
                        push(&format!("{}:MetadataDate", pf(NS_XMP)), &quick_xml::escape::escape(now));
                        push(&format!("{}:PickLabel", pf(NS_DIGIKAM)), &pick_label);
                        push(&format!("{}:pick", pf(NS_XMPDM)), &dm_pick);
                        if let Some(g) = dm_good {
                            push(&format!("{}:good", pf(NS_XMPDM)), g);
                        }
                        push(&format!("{}:flag", pf(NS_LC)), lc_flag);
                        if let Some(g) = gc_flag {
                            push(&format!("{}:Flag", pf(NS_GREYCARD)), g);
                        }
                        push(&format!("{}:flag", pf(NS_FOTORATING)), labels.pick.name());
                        if let Some(c) = extra.color.and_then(|c| c.xmp_name().map(|n| (c, n))) {
                            push(&format!("{}:Label", pf(NS_XMP)), c.1);
                            push(&format!("{}:ColorLabel", pf(NS_DIGIKAM)), &c.0.digikam().to_string());
                        }
                        if let Some(t) = &extra.taken {
                            push(&format!("{}:DateTimeOriginal", pf(NS_EXIF)), t);
                            push(&format!("{}:DateCreated", pf(NS_PHOTOSHOP)), t);
                        }
                        for (ns, local, v) in &simple {
                            push(&format!("{}:{local}", pf(ns)), v);
                        }
                    }
                    let name_len = name.len();
                    let start = BytesStart::from_content(content, name_len);
                    if first && empty {
                        // In Start/End aufteilen, falls Listen hinzukommen
                        let pending: Vec<&mut ListPlan> = lists.iter_mut().filter(|l| l.changed && !l.items.is_empty()).collect();
                        if pending.is_empty() {
                            w.write_event(Event::Empty(start))?;
                        } else {
                            w.write_event(Event::Start(start))?;
                            for l in pending {
                                write_list(&mut w, l, &list_name(&prefix_for, l), &rdf_prefix, depth + 1, true)?;
                            }
                            w.write_event(Event::Text(BytesText::from_escaped(format!("\n{}", " ".repeat(depth)))))?;
                            w.write_event(Event::End(BytesEnd::new(name)))?;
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
                // Verwaltete Eigenschaft im Elementformat direkt unter einem Description?
                let prop = if cur_desc == Some(depth) { bound(&res).and_then(|ns| prop_of(&ns, &local)) } else { None };
                if let Some(p) = prop {
                    match lists.iter_mut().find(|l| l.prop == p) {
                        Some(l) if !l.changed => {
                            // unverändert: durchreichen
                            flush!();
                            w.write_event(ev.borrow())?;
                            if !empty {
                                depth += 1;
                            }
                            continue;
                        }
                        Some(l) => {
                            // an Ort und Stelle ersetzen
                            if !l.done && !l.items.is_empty() {
                                flush!();
                                // Name wie im Original (Präfix ist dort gültig)
                                write_list(&mut w, l, e.name().as_ref(), &rdf_prefix, depth, false)?;
                            } else {
                                pending_ws = None;
                            }
                            l.done = true;
                        }
                        None => pending_ws = None,
                    }
                    if !empty {
                        depth += 1;
                        skip_until = Some(depth);
                    }
                    continue;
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
    // Probe: Das Ergebnis muss sich wieder einlesen lassen und die neuen Werte liefern.
    let check = read_labels(&out)?;
    if check != *labels {
        bail!("XMP-Zusammenführung fehlerhaft (gelesen {check:?}, erwartet {labels:?})");
    }
    if let Some(c) = extra.color {
        let got = read_color(&out)?;
        if got != c {
            bail!("XMP-Zusammenführung fehlerhaft (Farbe {got:?}, erwartet {c:?})");
        }
    }
    if !extra.fields.is_empty() {
        let got = read_meta(&out)?;
        for f in MetaField::ALL {
            if let Some(v) = extra.field(f) {
                let want = if f == MetaField::Creator { v.split(';').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; ") } else { v.to_string() };
                if got.get(f) != want {
                    bail!("XMP-Zusammenführung fehlerhaft ({f:?} {:?}, erwartet {want:?})", got.get(f));
                }
            }
        }
    }
    if let Some(t) = &extra.taken {
        let got = read_taken(&out)?;
        if got.as_deref() != Some(t.as_str()) {
            bail!("XMP-Zusammenführung fehlerhaft (Aufnahmezeit {got:?}, erwartet {t})");
        }
    }
    if !kws.is_empty() {
        let now_kws = read_keywords(&out)?;
        for (i, (k, add)) in kws.iter().enumerate() {
            // nur die letzte Änderung je Stichwort zählt
            if kws[i + 1..].iter().any(|(l, _)| l.eq_ignore_ascii_case(k)) {
                continue;
            }
            let has = now_kws.iter().any(|s| s.eq_ignore_ascii_case(k));
            if has != *add {
                bail!("XMP-Zusammenführung fehlerhaft (Stichwort {k}: {has}, erwartet {add})");
            }
        }
    }
    Ok(out)
}

/// Schreibt eine Stichwort-Liste; `depth` ist die Tiefe des Listen-Elements.
/// Zerlegt den Attributteil eines Start-Tags in (Leerraum davor, Name, `name="wert"`).
pub(crate) fn raw_attributes(raw: &str) -> Vec<(&str, &str, &str)> {
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let ws_start = i;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() && b[i] != b'/' {
            i += 1;
        }
        let key_end = i;
        if key_end == start {
            break; // Rest (z. B. "/")
        }
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'=') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let q = b[i];
        i += 1;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        i = (i + 1).min(b.len());
        out.push((&raw[ws_start..start], &raw[start..key_end], &raw[start..i]));
    }
    out
}

fn list_name(prefixes: &[(&str, String)], l: &ListPlan) -> String {
    let pf = prefixes.iter().find(|(n, _)| *n == l.ns).map(|(_, p)| p.clone()).unwrap_or_default();
    format!("{pf}:{}", l.local)
}

pub(crate) fn write_list(w: &mut Writer<Vec<u8>>, l: &ListPlan, name: &str, rdf: &str, depth: usize, leading_newline: bool) -> Result<()> {
    let rdfp = if rdf.is_empty() { String::new() } else { format!("{rdf}:") };
    let name = name.to_string();
    let ind = |d: usize| Event::Text(BytesText::from_escaped(format!("\n{}", " ".repeat(depth + d))));
    if leading_newline {
        w.write_event(ind(0))?;
    }
    w.write_event(Event::Start(BytesStart::new(name.clone())))?;
    w.write_event(ind(1))?;
    w.write_event(Event::Start(BytesStart::new(format!("{rdfp}{}", l.kind))))?;
    for it in &l.items {
        w.write_event(ind(2))?;
        let mut li = BytesStart::new(format!("{rdfp}li"));
        if l.kind == "Alt" {
            li.push_attribute(("xml:lang", "x-default"));
        }
        w.write_event(Event::Start(li))?;
        w.write_event(Event::Text(BytesText::new(it)))?;
        w.write_event(Event::End(BytesEnd::new(format!("{rdfp}li"))))?;
    }
    w.write_event(ind(1))?;
    w.write_event(Event::End(BytesEnd::new(format!("{rdfp}{}", l.kind))))?;
    w.write_event(ind(0))?;
    w.write_event(Event::End(BytesEnd::new(name)))?;
    Ok(())
}

/// Aktueller Zeitpunkt als XMP-Datum.
pub fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Schreibt die Bewertung in eine Sidecar-Datei (zusammenführen oder neu anlegen).
pub fn write_sidecar(path: &Path, labels: &Labels) -> Result<()> {
    write_sidecar_with(path, labels, &Extra::default())
}

/// Wie [`write_sidecar`], ändert zusätzlich Farbe bzw. ein Stichwort.
pub fn write_sidecar_with(path: &Path, labels: &Labels, extra: &Extra) -> Result<()> {
    let existing = match std::fs::read(path) {
        Ok(b) => Some(String::from_utf8(b).with_context(|| format!("{} ist kein UTF-8", path.display()))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("{} lesen", path.display())),
    };
    let out = merge_with(existing.as_deref(), labels, extra, &now_string()).with_context(|| format!("{} zusammenführen", path.display()))?;
    atomic_write(path, out.as_bytes())
}

pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(format!(
        ".{}.fotorating.tmp",
        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    ));
    std::fs::write(&tmp, data).with_context(|| format!("{} schreiben", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("{} ersetzen", path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// In JPG einbetten (optional)
// ---------------------------------------------------------------------------

const XMP_APP1_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// Liest das eingebettete XMP-Paket eines JPEG.
pub fn jpeg_xmp(jpeg: &[u8]) -> Option<String> {
    let (s, e) = find_xmp_segment(jpeg).ok()??;
    let payload = &jpeg[s + 4 + XMP_APP1_HEADER.len()..e];
    Some(String::from_utf8_lossy(payload).to_string())
}

/// (Segmentanfang, Segmentende) des XMP-APP1-Segments.
fn find_xmp_segment(jpeg: &[u8]) -> Result<Option<(usize, usize)>> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        bail!("kein JPEG");
    }
    let mut pos = 2;
    while pos + 4 <= jpeg.len() {
        if jpeg[pos] != 0xFF {
            bail!("JPEG-Segmentfehler bei {pos}");
        }
        let marker = jpeg[pos + 1];
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0xFF {
            pos += if marker == 0xFF { 1 } else { 2 };
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break; // Bilddaten beginnen
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        let end = pos + 2 + len;
        if end > jpeg.len() {
            bail!("JPEG-Segment zu lang");
        }
        if marker == 0xE1 && jpeg[pos + 4..end].starts_with(XMP_APP1_HEADER) {
            return Ok(Some((pos, end)));
        }
        pos = end;
    }
    Ok(None)
}

/// Position nach den führenden APPn-Segmenten (APP0/JFIF, APP1/Exif).
fn insert_position(jpeg: &[u8]) -> usize {
    let mut pos = 2;
    while pos + 4 <= jpeg.len() && jpeg[pos] == 0xFF && (0xE0..=0xE1).contains(&jpeg[pos + 1]) {
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        pos += 2 + len;
    }
    pos.min(jpeg.len())
}

/// Bettet die Bewertung in ein JPEG ein (vorhandenes XMP wird zusammengeführt).
pub fn embed_in_jpeg(jpeg: &[u8], labels: &Labels, now: &str) -> Result<Vec<u8>> {
    embed_in_jpeg_with(jpeg, labels, &Extra::default(), now)
}

/// Wie [`embed_in_jpeg`], ändert zusätzlich Farbe bzw. ein Stichwort.
pub fn embed_in_jpeg_with(jpeg: &[u8], labels: &Labels, extra: &Extra, now: &str) -> Result<Vec<u8>> {
    let seg = find_xmp_segment(jpeg)?;
    let existing = jpeg_xmp(jpeg);
    let mut packet = merge_with(existing.as_deref(), labels, extra, now)?;
    if existing.is_none() {
        packet = packet.trim_end().to_string();
    }
    let seg_len = 2 + XMP_APP1_HEADER.len() + packet.len();
    if seg_len > 0xFFFF {
        bail!("XMP zu groß für ein JPEG-Segment ({} Bytes)", packet.len());
    }
    let mut segment = Vec::with_capacity(seg_len + 2);
    segment.extend_from_slice(&[0xFF, 0xE1]);
    segment.extend_from_slice(&(seg_len as u16).to_be_bytes());
    segment.extend_from_slice(XMP_APP1_HEADER);
    segment.extend_from_slice(packet.as_bytes());
    let (a, b) = match seg {
        Some((s, e)) => (s, e),
        None => {
            let p = insert_position(jpeg);
            (p, p)
        }
    };
    let mut out = Vec::with_capacity(jpeg.len() + segment.len());
    out.extend_from_slice(&jpeg[..a]);
    out.extend_from_slice(&segment);
    out.extend_from_slice(&jpeg[b..]);
    Ok(out)
}

/// Bettet die Bewertung in eine JPG-Datei ein (atomar ersetzt).
pub fn embed_in_jpeg_file(path: &Path, labels: &Labels) -> Result<()> {
    embed_in_jpeg_file_with(path, labels, &Extra::default())
}

/// Wie [`embed_in_jpeg_file`], ändert zusätzlich Farbe bzw. ein Stichwort.
pub fn embed_in_jpeg_file_with(path: &Path, labels: &Labels, extra: &Extra) -> Result<()> {
    let data = std::fs::read(path).with_context(|| format!("{} lesen", path.display()))?;
    let out = embed_in_jpeg_with(&data, labels, extra, &now_string()).with_context(|| format!("{} einbetten", path.display()))?;
    atomic_write(path, &out)
}

#[cfg(test)]
mod coupled_tests {
    use super::*;

    fn l(pick: Pick, to_delete: bool) -> Labels {
        Labels { rating: 3, pick, to_delete }
    }

    #[test]
    fn delete_means_reject() {
        // vormerken lehnt ab, auch einen Pick
        assert_eq!(Labels::coupled(l(Pick::None, false), l(Pick::None, true)), l(Pick::Rejected, true));
        assert_eq!(Labels::coupled(l(Pick::Accepted, false), l(Pick::Accepted, true)), l(Pick::Rejected, true));
        // Vormerkung aufheben: Reject bleibt
        assert_eq!(Labels::coupled(l(Pick::Rejected, true), l(Pick::Rejected, false)), l(Pick::Rejected, false));
        // Pick oder Reject aufheben: Vormerkung fällt weg
        assert_eq!(Labels::coupled(l(Pick::Rejected, true), l(Pick::Accepted, true)), l(Pick::Accepted, false));
        assert_eq!(Labels::coupled(l(Pick::Rejected, true), l(Pick::None, true)), l(Pick::None, false));
        // Sterne ändern lässt beides stehen; alter Stand ohne Reject wird nachgezogen
        assert_eq!(Labels::coupled(l(Pick::Rejected, true), Labels { rating: 1, ..l(Pick::Rejected, true) }), Labels { rating: 1, ..l(Pick::Rejected, true) });
        assert_eq!(Labels::coupled(l(Pick::None, true), Labels { rating: 1, ..l(Pick::None, true) }), Labels { rating: 1, ..l(Pick::Rejected, true) });
        // ohne Vormerkung keine Änderung
        assert_eq!(Labels::coupled(l(Pick::None, false), l(Pick::Accepted, false)), l(Pick::Accepted, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_from_all_sources() {
        let xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:lr="http://ns.adobe.com/lightroom/1.0/" xmlns:digiKam="http://www.digikam.org/ns/1.0/">
<dc:subject><rdf:Bag><rdf:li>Urlaub</rdf:li><rdf:li>toDelete</rdf:li></rdf:Bag></dc:subject>
<lr:hierarchicalSubject><rdf:Bag><rdf:li>Personen|Erika</rdf:li><rdf:li>Urlaub</rdf:li></rdf:Bag></lr:hierarchicalSubject>
<digiKam:TagsList><rdf:Seq><rdf:li>Orte/Wien</rdf:li></rdf:Seq></digiKam:TagsList>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_keywords(xml).unwrap(), ["Urlaub", "Erika", "Wien"]);
    }

    const DIGIKAM: &str = r#"<?xpacket begin="﻿" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="XMP Core 4.4.0-Exiv2">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:digiKam="http://www.digikam.org/ns/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   xmp:Rating="2"
   digiKam:PickLabel="3"
   crs:Exposure2012="+0.50">
   <digiKam:TagsList>
    <rdf:Seq>
     <rdf:li>Lotte</rdf:li>
     <rdf:li>Mum &amp; Dad</rdf:li>
    </rdf:Seq>
   </digiKam:TagsList>
   <dc:subject>
    <rdf:Bag>
     <rdf:li>Lotte</rdf:li>
    </rdf:Bag>
   </dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    const ELEMENT_FORM: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="XMP Core 7.0">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" photoshop:SidecarForExtension="raf">
   <xmp:Rating>4</xmp:Rating>
   <xmp:Label>Red</xmp:Label>
  </rdf:Description>
  <rdf:Description rdf:about="" xmlns:darktable="http://darktable.sf.net/" darktable:xmp_version="5">
   <darktable:history><rdf:Seq><rdf:li darktable:operation="demosaic"/></rdf:Seq></darktable:history>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

    #[test]
    fn reads_digikam() {
        let l = read_labels(DIGIKAM).unwrap();
        assert_eq!(l, Labels { rating: 2, pick: Pick::Accepted, to_delete: false });
        let l = read_labels(ELEMENT_FORM).unwrap();
        assert_eq!(l, Labels { rating: 4, pick: Pick::None, to_delete: false });
    }

    #[test]
    fn merge_preserves_foreign_data() {
        let want = Labels { rating: 5, pick: Pick::Rejected, to_delete: true };
        let out = merge(Some(DIGIKAM), &want, "2026-12-06T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&out).unwrap(), want);
        assert!(out.contains(r#"crs:Exposure2012="+0.50""#), "{out}");
        assert!(out.contains("Mum &amp; Dad"));
        assert!(out.contains("<rdf:li>Lotte</rdf:li>"));
        assert!(out.contains(r#"xmpDM:pick="-1""#));
        assert!(out.contains(r#"digiKam:PickLabel="1""#));
        assert!(out.contains(r#"xmp:Rating="5""#));
        assert!(out.starts_with("<?xpacket"));
        assert!(out.trim_end().ends_with(r#"<?xpacket end="w"?>"#));
        // nur einmal vorhanden
        assert_eq!(out.matches("xmp:Rating").count(), 1);
        assert_eq!(out.matches("TagsList>").count(), 2);
        // zurücknehmen
        let back = Labels { rating: 0, pick: Pick::None, to_delete: false };
        let out2 = merge(Some(&out), &back, "2026-12-06T12:00:01+01:00").unwrap();
        assert_eq!(read_labels(&out2).unwrap(), back);
        assert!(!out2.contains(TO_DELETE));
        assert!(!out2.contains("xmpDM:good"));
        assert!(out2.contains("Mum &amp; Dad"));
    }

    #[test]
    fn merge_element_form_and_second_description() {
        let want = Labels { rating: 1, pick: Pick::Accepted, to_delete: true };
        let out = merge(Some(ELEMENT_FORM), &want, "2026-12-06T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&out).unwrap(), want);
        assert!(!out.contains("<xmp:Rating>"));
        assert!(out.contains("<xmp:Label>Red</xmp:Label>"));
        assert!(out.contains(r#"darktable:operation="demosaic""#));
        assert!(out.contains(r#"photoshop:SidecarForExtension="raf""#));
        assert!(out.contains(r#"xmlns:xmpDM="http://ns.adobe.com/xmp/1.0/DynamicMedia/""#));
    }

    #[test]
    fn new_sidecar() {
        let want = Labels { rating: 3, pick: Pick::None, to_delete: true };
        let out = merge(None, &want, "2026-12-06T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&out).unwrap(), want);
        assert!(out.contains("<dc:subject>"));
    }

    #[test]
    fn reads_rating_minus_one_as_reject() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="-1"/></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_labels(x).unwrap().pick, Pick::Rejected);
    }

    /// So speichert LightCraft 0.22 (`photo.saveMetadataToFile`): eigenes zweites
    /// Description mit `xmp:Rating`/`lc:flag` als Element, alte Flags der anderen bleiben stehen.
    const LIGHTCRAFT: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description
    rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:xmpDM="http://ns.adobe.com/xmp/1.0/DynamicMedia/"
    xmlns:digiKam="http://www.digikam.org/ns/1.0/"
    digiKam:PickLabel="3"
    xmpDM:pick="1"
    xmpDM:good="True"/>
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:lc="http://ns.lightcraft.app/lc/1.0/">
   <xmp:Rating>4</xmp:Rating>
   <xmp:Label>Red</xmp:Label>
   <lc:settings>{"version":1}</lc:settings>
   <lc:flag>reject</lc:flag>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    #[test]
    fn lightcraft_flag() {
        // lc:flag geht vor den stehengebliebenen Flags von digiKam/Lightroom
        assert_eq!(read_labels(LIGHTCRAFT).unwrap(), Labels { rating: 4, pick: Pick::Rejected, to_delete: false });
        let none = LIGHTCRAFT.replace("<lc:flag>reject</lc:flag>", "<lc:flag>none</lc:flag>");
        assert_eq!(read_labels(&none).unwrap().pick, Pick::None);

        let want = Labels { rating: 2, pick: Pick::Accepted, to_delete: false };
        let out = merge(Some(LIGHTCRAFT), &want, "2026-12-07T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&out).unwrap(), want);
        assert!(out.contains(r#"lc:flag="pick""#), "{out}");
        assert!(!out.contains("<lc:flag>"));
        assert!(!out.contains("<xmp:Rating>"));
        assert!(out.contains(r#"<lc:settings>{"version":1}</lc:settings>"#));
        assert!(out.contains("<xmp:Label>Red</xmp:Label>"));
        let off = merge(Some(&out), &Labels { pick: Pick::None, ..want }, "2026-12-07T12:00:01+01:00").unwrap();
        assert!(off.contains(r#"lc:flag="none""#), "{off}");
        // neue Sidecar trägt das Flag ebenfalls
        let new = merge(None, &Labels { rating: 0, pick: Pick::Rejected, to_delete: false }, "2026-12-07T12:00:00+01:00").unwrap();
        assert!(new.contains(r#"xmlns:lc="http://ns.lightcraft.app/lc/1.0/""#));
        assert!(new.contains(r#"lc:flag="reject""#));
    }

    #[test]
    fn jpeg_embed_roundtrip() {
        // Minimal-JPEG: SOI, APP0, SOS, Daten, EOI
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, b'J', b'F'];
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 1, 2, 3, 0xFF, 0xD9]);
        let l = Labels { rating: 4, pick: Pick::Accepted, to_delete: false };
        let out = embed_in_jpeg(&j, &l, "2026-12-06T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&jpeg_xmp(&out).unwrap()).unwrap(), l);
        assert!(out.ends_with(&[0xFF, 0xDA, 0x00, 0x02, 1, 2, 3, 0xFF, 0xD9]));
        let l2 = Labels { rating: 1, ..l };
        let out2 = embed_in_jpeg(&out, &l2, "2026-12-06T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&jpeg_xmp(&out2).unwrap()).unwrap(), l2);
        assert_eq!(out2.windows(XMP_APP1_HEADER.len()).filter(|w| *w == XMP_APP1_HEADER).count(), 1);
    }

    // ----- Greycard ---------------------------------------------------------------------

    /// So schreibt Greycard (`greycard-edit-io/src/xmp.rs`) ein neues Sidecar: Elementform in
    /// einem eigenen `rdf:Description`, Reject ohne Sterne als `xmp:Rating=-1` plus
    /// `greycard:Flag`, dazu Farbe, Stichwörter, Drehung und Zeitkorrektur.
    const GREYCARD: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"greycard\">
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">
  <rdf:Description rdf:about=\"\"
    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"
    xmlns:greycard=\"https://greycard.org/ns/1.0/\"
    xmlns:dc=\"http://purl.org/dc/elements/1.1/\"
    xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\">
    <xmp:Rating>-1</xmp:Rating>
    <xmp:Label>Red</xmp:Label>
    <greycard:Flag>reject</greycard:Flag>
    <dc:subject>
     <rdf:Bag>
      <rdf:li>Urlaub</rdf:li>
      <rdf:li>Erika</rdf:li>
     </rdf:Bag>
    </dc:subject>
    <tiff:Orientation>6</tiff:Orientation>
    <greycard:TimeShift>300</greycard:TimeShift>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end=\"w\"?>
";

    #[test]
    fn reads_greycard_sidecar() {
        assert_eq!(read_labels(GREYCARD).unwrap(), Labels { rating: 0, pick: Pick::Rejected, to_delete: false });
        assert_eq!(read_keywords(GREYCARD).unwrap(), ["Urlaub", "Erika"]);
        // Pick mit Sternen, Attributform
        let pick = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:greycard="https://greycard.org/ns/1.0/" xmp:Rating="3" greycard:Flag="Pick"/></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_labels(pick).unwrap(), Labels { rating: 3, pick: Pick::Accepted, to_delete: false });
    }

    #[test]
    fn merge_into_greycard_sidecar_keeps_its_data() {
        let want = Labels { rating: 4, pick: Pick::Accepted, to_delete: true };
        let out = merge(Some(GREYCARD), &want, "2026-12-07T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&out).unwrap(), want);
        // Greycard liest: Sterne, Pick (greycard:Flag), Stichwörter
        assert!(out.contains(r#"xmp:Rating="4""#), "{out}");
        assert!(out.contains(r#"greycard:Flag="pick""#), "{out}");
        assert!(!out.contains("<greycard:Flag>"), "alte Elementform entfernt: {out}");
        assert_eq!(out.matches("xmlns:greycard=").count(), 1, "vorhandenes Präfix genutzt");
        assert!(out.contains(r#"fotoRating:flag="pick""#));
        // Greycards übrige Daten bleiben
        for keep in ["<xmp:Label>Red</xmp:Label>", "<tiff:Orientation>6</tiff:Orientation>", "<greycard:TimeShift>300</greycard:TimeShift>", "<rdf:li>Erika</rdf:li>"] {
            assert!(out.contains(keep), "{keep} fehlt: {out}");
        }
        assert_eq!(read_keywords(&out).unwrap(), ["Urlaub", "Erika"]);
        // Flag entfernen: greycard:Flag verschwindet (wie Greycard es selbst schreibt)
        let none = Labels { rating: 2, pick: Pick::None, to_delete: false };
        let out2 = merge(Some(&out), &none, "2026-12-07T12:00:01+01:00").unwrap();
        assert_eq!(read_labels(&out2).unwrap(), none);
        assert!(!out2.contains("greycard:Flag"), "{out2}");
        assert!(out2.contains("<greycard:TimeShift>300</greycard:TimeShift>"));
    }

    #[test]
    fn new_sidecar_has_greycard_flag() {
        let out = merge(None, &Labels { rating: 0, pick: Pick::Rejected, to_delete: false }, "2026-12-07T12:00:00+01:00").unwrap();
        assert!(out.contains(r#"xmlns:greycard="https://greycard.org/ns/1.0/""#));
        assert!(out.contains(r#"greycard:Flag="reject""#));
        assert!(out.contains(r#"xmp:Rating="0""#), "weiterhin kein -1 (DxO/digiKam)");
    }

    /// Andere Programme ändern nur ihr eigenes Feld; der Merker zeigt, welches neu ist.
    #[test]
    fn foreign_flag_changes_win_over_stale_fields() {
        let pick = Labels { rating: 3, pick: Pick::Accepted, to_delete: false };
        let ours = merge(None, &pick, "2026-12-07T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&ours).unwrap(), pick);
        // Greycard nimmt den Pick zurück: entfernt greycard:Flag, lässt lc:flag/PickLabel stehen
        let gc_none = ours.replace(r#"greycard:Flag="pick""#, "");
        assert_eq!(read_labels(&gc_none).unwrap().pick, Pick::None);
        // Greycard verwirft ohne Sterne: greycard:Flag=reject, xmp:Rating=-1
        let gc_reject = ours.replace(r#"greycard:Flag="pick""#, r#"greycard:Flag="reject""#).replace(r#"xmp:Rating="3""#, r#"xmp:Rating="-1""#);
        assert_eq!(read_labels(&gc_reject).unwrap(), Labels { rating: 0, pick: Pick::Rejected, to_delete: false });
        // LightCraft ändert nur lc:flag
        let lc = ours.replace(r#"lc:flag="pick""#, r#"lc:flag="reject""#);
        assert_eq!(read_labels(&lc).unwrap().pick, Pick::Rejected);
        // Lightroom ändert nur xmpDM:pick
        let lr = ours.replace(r#"xmpDM:pick="1""#, r#"xmpDM:pick="0""#);
        assert_eq!(read_labels(&lr).unwrap().pick, Pick::None);
        // digiKam setzt „offen“
        let dk = ours.replace(r#"digiKam:PickLabel="3""#, r#"digiKam:PickLabel="2""#);
        assert_eq!(read_labels(&dk).unwrap().pick, Pick::Pending);
        // Pending selbst bleibt stabil (lc:flag=none, kein greycard:Flag)
        let pending = Labels { rating: 1, pick: Pick::Pending, to_delete: false };
        let p = merge(None, &pending, "2026-12-07T12:00:00+01:00").unwrap();
        assert_eq!(read_labels(&p).unwrap(), pending);
    }

    #[test]
    fn raw_sidecar_only_beside_other_pictures() {
        let d = Path::new("D:/x");
        let e = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(raw_sidecars(d, "A", &e(&["RAF", "JPG"])), vec![d.join("A.RAF.xmp")]);
        assert_eq!(raw_sidecars(d, "A", &e(&["RAF", "HIF", "JPG"])), vec![d.join("A.RAF.xmp")]);
        assert!(raw_sidecars(d, "A", &e(&["RAF"])).is_empty(), "allein liest Greycard A.xmp");
        assert!(raw_sidecars(d, "A", &e(&["JPG", "HIF"])).is_empty());
        assert!(raw_sidecars(d, "A", &e(&["RAF", "dop"])).is_empty(), "Sidecar ist kein Bild");
        assert_eq!(write_targets(d, "A", &e(&["RAF", "JPG"]), true), vec![d.join("A.xmp"), d.join("A.RAF.xmp")]);
        assert_eq!(write_targets(d, "A", &e(&["RAF", "JPG"]), false), vec![d.join("A.xmp")]);
    }

    #[test]
    fn color_label_and_keyword() {
        let l = Labels { rating: 3, pick: Pick::Accepted, to_delete: true };
        // ohne Extra bleibt eine fremde Farbe (Element-Form) erhalten
        let lr = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:digiKam="http://www.digikam.org/ns/1.0/" digiKam:ColorLabel="1">
<xmp:Label>Red</xmp:Label>
<dc:subject xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Bag><rdf:li>Urlaub</rdf:li></rdf:Bag></dc:subject>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_color(lr).unwrap(), ColorLabel::Red);
        let kept = merge(Some(lr), &l, "N").unwrap();
        assert!(kept.contains("<xmp:Label>Red</xmp:Label>"));
        assert_eq!(read_color(&kept).unwrap(), ColorLabel::Red);
        // Farbe ändern: alte Felder weg, neue als Attribute
        let blue = merge_with(Some(&kept), &l, &Extra { color: Some(ColorLabel::Blue), keywords: vec![], ..Default::default() }, "N").unwrap();
        assert!(!blue.contains("<xmp:Label>"), "{blue}");
        assert!(blue.contains(r#"xmp:Label="Blue""#) && blue.contains(r#"digiKam:ColorLabel="5""#), "{blue}");
        assert_eq!(read_color(&blue).unwrap(), ColorLabel::Blue);
        assert_eq!(read_labels(&blue).unwrap(), l);
        // entfernen
        let none = merge_with(Some(&blue), &l, &Extra { color: Some(ColorLabel::None), keywords: vec![], ..Default::default() }, "N").unwrap();
        assert!(!none.contains("xmp:Label") && !none.contains("ColorLabel="), "{none}");
        assert_eq!(read_color(&none).unwrap(), ColorLabel::None);
        // nur digiKam-Zahl
        assert_eq!(read_color(&none.replace("rdf:about=\"\"", "rdf:about=\"\" digiKam:ColorLabel=\"4\"")).unwrap(), ColorLabel::Green);
        // Stichwort hinzufügen und entfernen; andere bleiben
        let nsfw = merge_with(Some(&none), &l, &Extra { color: None, keywords: vec![("nsfw".into(), true)], ..Default::default() }, "N").unwrap();
        assert_eq!(read_keywords(&nsfw).unwrap(), ["Urlaub", "nsfw"]);
        assert!(read_labels(&nsfw).unwrap().to_delete);
        let again = merge_with(Some(&nsfw), &l, &Extra { color: None, keywords: vec![("NSFW".into(), true)], ..Default::default() }, "N").unwrap();
        assert_eq!(read_keywords(&again).unwrap(), ["Urlaub", "nsfw"]);
        let off = merge_with(Some(&again), &l, &Extra { color: None, keywords: vec![("nsfw".into(), false)], ..Default::default() }, "N").unwrap();
        assert_eq!(read_keywords(&off).unwrap(), ["Urlaub"]);
        // neue Datei
        let fresh = merge_with(None, &Labels::default(), &Extra { color: Some(ColorLabel::Purple), keywords: vec![("nsfw".into(), true)], ..Default::default() }, "N").unwrap();
        assert_eq!(read_all(&fresh).unwrap(), (Labels::default(), ColorLabel::Purple, vec!["nsfw".to_string()]));
        // mehrere Änderungen: umbenennen (auch nur Groß-/Kleinschreibung), hierarchische Einträge
        let hier = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:lr="http://ns.adobe.com/lightroom/1.0/">
<dc:subject><rdf:Bag><rdf:li>urlaub</rdf:li><rdf:li>Erika</rdf:li></rdf:Bag></dc:subject>
<lr:hierarchicalSubject><rdf:Bag><rdf:li>Personen|Erika</rdf:li></rdf:Bag></lr:hierarchicalSubject>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let ops = Extra { color: None, keywords: vec![("urlaub".into(), false), ("Urlaub".into(), true), ("Erika".into(), false), ("Meer".into(), true), ("toDelete".into(), true)], ..Default::default() };
        let out = merge_with(Some(hier), &Labels::default(), &ops, "N").unwrap();
        assert_eq!(read_keywords(&out).unwrap(), ["Urlaub", "Meer"]);
        assert!(!read_labels(&out).unwrap().to_delete, "toDelete nur über die Bewertung");
        assert_eq!(ColorLabel::parse("Grün"), Some(ColorLabel::Green));
        assert_eq!(ColorLabel::parse("Approved"), None);
    }

    #[test]
    fn capture_time_in_sidecar() {
        assert_eq!(norm_taken("2019-05-04T10:11:12.34+02:00").as_deref(), Some("2019-05-04T10:11:12"));
        assert_eq!(norm_taken("2019:05:04 10:11:12").as_deref(), Some("2019-05-04T10:11:12"));
        assert_eq!(norm_taken("2019-05-04T10:11").as_deref(), Some("2019-05-04T10:11:00"));
        assert_eq!(norm_taken("2019-05-04"), None);
        assert_eq!(norm_taken("Unsinn ohne Datum"), None);
        assert_eq!(with_year("2009-05-04T10:11:12", 2019).as_deref(), Some("2019-05-04T10:11:12"));
        assert_eq!(with_year("2024-02-29T08:00:00", 2023).as_deref(), Some("2023-02-28T08:00:00"));
        assert_eq!(with_year("2024-02-29T08:00:00", 12), None);
        assert_eq!(shifted("2009-05-04T10:11:12", -90).as_deref(), Some("2009-05-04T08:41:12"));
        assert_eq!(shifted("2009-12-31T23:30:00", 60).as_deref(), Some("2010-01-01T00:30:00"));
        assert_eq!(shifted("", 60), None);

        let l = Labels { rating: 3, pick: Pick::Accepted, to_delete: false };
        let base = merge_with(None, &l, &Extra::keyword("Urlaub", true), "N").unwrap();
        // ohne Änderung der Zeit: keine Datumsfelder, keine neuen Namensräume
        assert!(!base.contains("DateTimeOriginal") && !base.contains(NS_EXIF));
        assert_eq!(read_taken(&base).unwrap(), None);
        let t = Extra { taken: Some("2019-05-04T10:11:12".into()), ..Default::default() };
        let dated = merge_with(Some(&base), &l, &t, "N").unwrap();
        assert_eq!(read_taken(&dated).unwrap().as_deref(), Some("2019-05-04T10:11:12"));
        assert_eq!(read_keywords(&dated).unwrap(), ["Urlaub"]);
        assert_eq!(read_labels(&dated).unwrap(), l);
        // erneut ändern ersetzt, andere Änderungen lassen die Zeit stehen
        let t2 = Extra { taken: Some("2018-05-04T10:11:12".into()), ..Default::default() };
        let again = merge_with(Some(&dated), &l, &t2, "N").unwrap();
        assert_eq!(again.matches("DateTimeOriginal").count(), 1);
        assert_eq!(read_taken(&again).unwrap().as_deref(), Some("2018-05-04T10:11:12"));
        let kept = merge_with(Some(&again), &l, &Extra::keyword("Berg", true), "N").unwrap();
        assert_eq!(read_taken(&kept).unwrap().as_deref(), Some("2018-05-04T10:11:12"));
        // Lightroom-Form als Element mit Zeitzone wird gelesen und beim Ändern ersetzt
        let lr = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/"><exif:DateTimeOriginal>2009-07-01T12:00:00.50+02:00</exif:DateTimeOriginal></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_taken(lr).unwrap().as_deref(), Some("2009-07-01T12:00:00"));
        let fixed = merge_with(Some(lr), &l, &Extra { taken: Some("2019-07-01T12:00:00".into()), ..Default::default() }, "N").unwrap();
        assert_eq!(fixed.matches("DateTimeOriginal").count(), 1, "{fixed}");
        assert_eq!(read_taken(&fixed).unwrap().as_deref(), Some("2019-07-01T12:00:00"));
        // ungültige Zeit wird nicht geschrieben
        assert!(merge_with(None, &l, &Extra { taken: Some("2019-13-01T00:00:00".into()), ..Default::default() }, "N").is_err());
    }

    #[test]
    fn meta_fields_in_sidecar() {
        use MetaField::*;
        let l = Labels { rating: 2, ..Default::default() };
        let base = merge_with(None, &l, &Extra::keyword("Urlaub", true), "N").unwrap();
        // ohne Änderung: keine neuen Felder und Namensräume
        assert!(!base.contains(NS_TIFF) && !base.contains("dc:title"));
        assert_eq!(read_meta(&base).unwrap(), Meta::default());
        let set = Extra {
            fields: vec![
                (Make, "Otto & Söhne".into()),
                (Model, "Box \"Lotte\"".into()),
                (Lens, "50 mm <1:2>".into()),
                (Title, "Weihnachtsmarkt".into()),
                (Description, "Erika am Stand".into()),
                (Creator, "Hanna; Otto".into()),
                (Rights, "© Hanna".into()),
            ],
            ..Default::default()
        };
        let out = merge_with(Some(&base), &l, &set, "N").unwrap();
        let m = read_meta(&out).unwrap();
        assert_eq!(m.make, "Otto & Söhne");
        assert_eq!(m.model, "Box \"Lotte\"");
        assert_eq!(m.lens, "50 mm <1:2>");
        assert_eq!((m.title.as_str(), m.description.as_str(), m.creator.as_str(), m.rights.as_str()), ("Weihnachtsmarkt", "Erika am Stand", "Hanna; Otto", "© Hanna"));
        assert!(out.contains("xml:lang=\"x-default\""), "{out}");
        assert_eq!(read_keywords(&out).unwrap(), ["Urlaub"]);
        assert_eq!(read_labels(&out).unwrap(), l);
        // andere Änderungen lassen die Felder stehen
        let kept = merge_with(Some(&out), &l, &Extra::keyword("Berg", true), "N").unwrap();
        assert_eq!(read_meta(&kept).unwrap(), m);
        // ein Feld ändern, eines leeren (entfernt), Rest bleibt
        let ch = Extra { fields: vec![(Title, "Urlaub".into()), (Make, String::new())], ..Default::default() };
        let out2 = merge_with(Some(&kept), &l, &ch, "N").unwrap();
        let m2 = read_meta(&out2).unwrap();
        assert_eq!((m2.title.as_str(), m2.make.as_str(), m2.model.as_str()), ("Urlaub", "", "Box \"Lotte\""));
        assert_eq!(out2.matches("dc:title").count(), 2, "{out2}");
        // Lightroom-Form (Elemente, mehrere Sprachen) wird ersetzt
        let lr = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/"><tiff:Model>X1</tiff:Model><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Alt</rdf:li><rdf:li xml:lang="en">Old</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read_meta(lr).unwrap().model, "X1");
        let fixed = merge_with(Some(lr), &l, &Extra { fields: vec![(Title, "Neu".into()), (Model, "X2".into())], ..Default::default() }, "N").unwrap();
        let mf = read_meta(&fixed).unwrap();
        assert_eq!((mf.title.as_str(), mf.model.as_str()), ("Neu", "X2"));
        assert_eq!(fixed.matches("tiff:Model").count(), 1, "{fixed}");
        assert!(!fixed.contains("Old"), "{fixed}");
    }
}
