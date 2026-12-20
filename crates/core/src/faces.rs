//! Gesichter und Personen (Tabellen `persons`, `faces`, `face_rejections`, `face_scans`
//! aus Schema v3).
//!
//! * Merkmalsvektoren (`faces.embedding`): f32 little endian, L2-normiert; Vergleich per
//!   Kosinus-Ähnlichkeit.
//! * Vorschläge: Jedes nicht zugeordnete Gesicht wird mit den bestätigten Gesichtern jeder
//!   (nicht ausgeblendeten) Person verglichen; Maß ist der Mittelwert der `k` ähnlichsten
//!   bestätigter Gesichter. Abgelehnte Personen (`face_rejections`) werden nie vorgeschlagen.
//!   Jedes Gesicht bekommt nur die Person mit der höchsten Ähnlichkeit; erst wenn sie abgelehnt
//!   ist, kommt die nächste dran. Pro Bild kommt eine Person höchstens einmal vor: Ist sie dort
//!   schon bestätigt, wird sie für kein weiteres Gesicht vorgeschlagen; passen mehrere Gesichter
//!   am besten zu ihr, bekommt sie das ähnlichste, die anderen bekommen keinen Vorschlag – keine
//!   Ersatzperson ([`assign_photo`]). Je mehr Personen benannt sind, desto seltener landet ein
//!   fremdes Gesicht so bei einer bekannten Person.
//! * Gruppierung unbekannter Gesichter: Schwerpunkt-Verfahren mit anschließendem
//!   Zusammenfassen ähnlicher Gruppen, damit eine ganze Gruppe auf einmal benannt werden kann.
//! * Scan-Verwaltung: `face_scans` merkt sich (Pfad, mtime, Modell); unveränderte Dateien
//!   werden übersprungen.
//! * Kopfdrehung: YuNet liefert je Gesicht 5 Merkmalspunkte (`faces.landmarks`); daraus
//!   schätzt [`estimate_yaw`] den Betrag der Drehung (`faces.yaw`, Grad, 0 = frontal). Für
//!   ältere Scans trägt `fotofaces::landmarks` das einmal nach ([`store_landmarks`]).
//!
//! * Was als Gesicht zählt ([`Accept`], Tabelle `face_settings`, für alle Programme gleich):
//!   Unbekannte Gesichter unter der Mindestgröße bzw. -sicherheit erscheinen weder bei den
//!   unbekannten Gesichtern noch in Vorschlägen. Nichts wird dabei geändert – wer die Grenze
//!   senkt, sieht sie wieder. Bestätigte Gesichter bleiben immer.
//!
//! * Gesichtserkennung je Ordner ausschalten ([`exclude_folder`], Tabelle `face_excluded`):
//!   Der Ordner samt Unterordnern wird nicht mehr untersucht und seine Sidecar-Regionen nicht
//!   mehr eingelesen; seine Gesichter und Scan-Einträge verschwinden aus der Library, als wäre
//!   er nie untersucht worden. Ob die Sidecars die Regionen behalten, entscheidet der Aufrufer
//!   ([`crate::xmp_faces::strip_group`]).
//!
//! Koordinaten in der Datenbank: normiert 0..1 auf dem **gedrehten** Bild (EXIF-Orientierung
//! angewandt), linke obere Ecke + Breite/Höhe. Die XMP-Regionen (MWG) rechnet
//! [`crate::xmp_faces`] um.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use rusqlite::{params, OptionalExtension};

use crate::library::Library;

pub const STATE_NEW: &str = "new";
pub const STATE_SUGGESTED: &str = "suggested";
pub const STATE_CONFIRMED: &str = "confirmed";
pub const STATE_IGNORED: &str = "ignored";
/// Nur in Abfrageergebnissen (nie gespeichert): Gesicht einer ausgeblendeten Person – als
/// erkanntes Gesicht ohne Namen zeigen.
pub const STATE_HIDDEN: &str = "hidden";

pub const SOURCE_AUTO: &str = "auto";
pub const SOURCE_MANUAL: &str = "manual";
pub const SOURCE_XMP: &str = "xmp";

/// Wurzel der Personen-Stichwörter in `lr:hierarchicalSubject` (`Personen|Erika`).
pub const PERSON_ROOT: &str = "Personen";

/// Modellkennung für Sidecar-Einträge in `face_scans` (eingelesene MWG-Regionen).
pub const XMP_SCAN_MODEL: &str = "xmp";

// ---------------------------------------------------------------------------
// Geometrie und Vektoren
// ---------------------------------------------------------------------------

/// Gesichtsrahmen, normiert 0..1 auf dem gedrehten Bild, links oben.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl FaceBox {
    pub fn iou(&self, o: &FaceBox) -> f32 {
        let ix = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let iy = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        if ix <= 0.0 || iy <= 0.0 {
            return 0.0;
        }
        let inter = ix * iy;
        let union = self.w * self.h + o.w * o.h - inter;
        if union <= 0.0 { 0.0 } else { inter / union }
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    /// Auf 0..1 begrenzt.
    pub fn clamped(self) -> FaceBox {
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        FaceBox { x, y, w: self.w.min(1.0 - x).max(0.0), h: self.h.min(1.0 - y).max(0.0) }
    }
}

pub fn emb_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

pub fn blob_to_emb(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

/// Kosinus-Ähnlichkeit (−1..1).
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut d, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 { 0.0 } else { d / (na.sqrt() * nb.sqrt()) }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

// ---------------------------------------------------------------------------
// Kopfhaltung aus den Merkmalspunkten (rein)
// ---------------------------------------------------------------------------

/// Die 5 Merkmalspunkte von YuNet: rechtes Auge, linkes Auge, Nasenspitze, rechter und
/// linker Mundwinkel – „rechts/links“ aus Sicht der Person, bei Blick zur Kamera im Bild
/// also von links nach rechts.
pub type Landmarks = [(f32, f32); 5];

/// Maßstab für [`estimate_yaw`]: `yaw = 90° · (1 − e^(−|versatz| / YAW_SCALE))`.
/// Angepasst an gut 100 Gesichtern aus einer echten Library (Augenmaß gegen Versatz):
/// Versatz 0,35 ≈ 18°, 1,2 ≈ 48°, 2,5 ≈ 70°, 5 ≈ 86°. Ein reines `atan` (einfaches
/// Kopfmodell) passte schlechter, weil YuNet bei starker Drehung das verdeckte Auge und den
/// verdeckten Mundwinkel neben das Gesicht legt und der Versatz dann zu klein ausfällt.
pub const YAW_SCALE: f32 = 1.6;

/// Rein: seitlicher Versatz der Nasenspitze gegenüber der Gesichtsmitte (Linie Augenmitte →
/// Mundmitte) im Verhältnis zur halben Augen-/Mundbreite quer zu dieser Linie. Bei Blick
/// zur Kamera ≈ 0; dreht sich der Kopf um `θ`, wandert die (weiter vorn liegende)
/// Nasenspitze um `d·sin θ` zur Seite, während Augen- und Mundbreite auf `cos θ`
/// schrumpfen – der Versatz wächst etwa mit `tan θ`. Die Mittellinie dient zugleich als
/// Senkrechte: Sie bleibt beim Drehen erhalten und gleicht eine Kopfneigung (Roll) aus,
/// auch wenn Augen und Mundwinkel im Profil zusammenfallen.
/// Positiv = Nase rechts der Mittellinie (bei aufrechtem Kopf: im Bild rechts).
/// `None` bei unbrauchbaren Punkten (Augen- und Mundmitte fallen zusammen, nicht endlich).
pub fn nose_offset(kps: &Landmarks) -> Option<f32> {
    if kps.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return None;
    }
    let [re, le, nose, rm, lm] = *kps;
    let eye = ((re.0 + le.0) / 2.0, (re.1 + le.1) / 2.0);
    let mouth = ((rm.0 + lm.0) / 2.0, (rm.1 + lm.1) / 2.0);
    let down = (mouth.0 - eye.0, mouth.1 - eye.1);
    let v = down.0.hypot(down.1);
    if v <= 1e-6 {
        return None;
    }
    // Querachse: senkrecht zur Mittellinie, bei aufrechtem Kopf nach rechts
    let across = (down.1 / v, -down.0 / v);
    let proj = |p: (f32, f32)| p.0 * across.0 + p.1 * across.1;
    let half = (proj((le.0 - re.0, le.1 - re.1)).abs() + proj((lm.0 - rm.0, lm.1 - rm.1)).abs()) / 4.0;
    let n = proj((nose.0 - eye.0, nose.1 - eye.1));
    Some(n / half.max(v * 1e-3))
}

/// Rein: geschätzter **Betrag** der Kopfdrehung (links/rechts) in Grad: 0 = Blick zur
/// Kamera, 90 = Profil (siehe [`nose_offset`], [`YAW_SCALE`]). Grob – etwa ±15°; YuNet
/// findet starke Profile oft gar nicht, dann gibt es keinen Wert.
pub fn estimate_yaw(kps: &Landmarks) -> Option<f32> {
    nose_offset(kps).map(|r| 90.0 * (1.0 - (-r.abs() / YAW_SCALE).exp()))
}

/// Merkmalspunkte als BLOB: 10 × f32 little endian (x, y je Punkt, normiert wie die Rahmen).
pub fn landmarks_to_blob(kps: &Landmarks) -> Vec<u8> {
    kps.iter().flat_map(|(x, y)| [*x, *y]).flat_map(|f| f.to_le_bytes()).collect()
}

/// Umkehrung von [`landmarks_to_blob`]; `None` bei falscher Länge.
pub fn blob_to_landmarks(b: &[u8]) -> Option<Landmarks> {
    let v = blob_to_emb(b);
    if v.len() != 10 {
        return None;
    }
    Some(std::array::from_fn(|i| (v[2 * i], v[2 * i + 1])))
}

// ---------------------------------------------------------------------------
// Vorschläge (rein, ohne Datenbank)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SuggestParams {
    /// Mindestähnlichkeit für einen Vorschlag
    pub min_score: f32,
    /// Abstand zur zweitbesten Person
    pub margin: f32,
    /// Anzahl der ähnlichsten bestätigten Gesichter, über die gemittelt wird
    pub k: usize,
    /// Höchstzahl bestätigter Gesichter je Person (gleichmäßig ausgedünnt)
    pub max_examples: usize,
    /// Serie: bestätigte Gesichter derselben Person im selben Ordner, höchstens so viele
    /// Sekunden vor/nach der Aufnahme, zählen zusätzlich (0 = aus), siehe [`refresh_suggestions`]
    pub series_secs: i64,
}

impl Default for SuggestParams {
    fn default() -> Self {
        // SFace: gleiche Person ab Kosinus ≈ 0,363 (OpenCV); für Vorschläge etwas strenger.
        SuggestParams { min_score: 0.40, margin: 0.04, k: 3, max_examples: 300, series_secs: 60 }
    }
}

/// Bestätigte Gesichter einer Person (normierte Vektoren).
pub struct PersonExamples {
    pub person: i64,
    pub embs: Vec<Vec<f32>>,
}

/// Ähnlichkeit eines Gesichts zu einer Person: Mittel der `k` besten Treffer.
pub fn person_score(emb: &[f32], examples: &[Vec<f32>], k: usize) -> f32 {
    if examples.is_empty() {
        return -1.0;
    }
    let mut best: Vec<f32> = Vec::with_capacity(k + 1);
    for e in examples {
        let s = dot(emb, e);
        if best.len() < k {
            best.push(s);
            best.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        } else if s > best[k - 1] {
            best[k - 1] = s;
            best.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        }
    }
    best.iter().sum::<f32>() / best.len() as f32
}

/// Beste Person für ein Gesicht oder `None`. `rejected(person)` schließt Personen aus.
pub fn best_person(emb: &[f32], persons: &[PersonExamples], rejected: impl Fn(i64) -> bool, p: &SuggestParams) -> Option<(i64, f32)> {
    best_person_series(emb, persons, rejected, p, |_| 0.0)
}

/// Wie [`best_person`]; `series(person)` = Ähnlichkeit zum ähnlichsten bestätigten Gesicht
/// dieser Person in derselben Serie (0 = keins). Der Score ist dann das Maximum aus beiden.
/// Gemessen an einer echten Library (bestätigte Gesichter, Fremde, Ablehnungen) bleibt die
/// Trefferquote bei hohen Schwellen gleich (≈ 99,7 % ab 0,65), es werden aber deutlich mehr
/// Gesichter sicher erkannt (ab 0,70: 86 % statt 79 % der bestätigten).
pub fn best_person_series(
    emb: &[f32],
    persons: &[PersonExamples],
    rejected: impl Fn(i64) -> bool,
    p: &SuggestParams,
    series: impl Fn(i64) -> f32,
) -> Option<(i64, f32)> {
    pick_person(&ranked_persons(emb, persons, rejected, p, series), |_| false, p)
}

/// Kandidat für ein Gesicht: (Person, Ähnlichkeit nach dem Bild allein, mit Serienbonus).
pub type Ranked = (i64, f32, f32);

/// Alle nicht abgelehnten Personen für ein Gesicht, ähnlichste (nach dem Bild allein) zuerst.
pub fn ranked_persons(
    emb: &[f32],
    persons: &[PersonExamples],
    rejected: impl Fn(i64) -> bool,
    p: &SuggestParams,
    series: impl Fn(i64) -> f32,
) -> Vec<Ranked> {
    let mut v: Vec<Ranked> = persons
        .iter()
        .filter(|pe| !rejected(pe.person))
        .map(|pe| {
            let s = person_score(emb, &pe.embs, p.k.max(1));
            (pe.person, s, s)
        })
        .collect();
    // stabil: bei Gleichstand gewinnt die zuerst gelistete Person
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    // Serienbonus nur für die vordersten Plätze: weiter hinten wird nie vorgeschlagen, und
    // so viele Personen sind auf einem Bild kaum schon vergeben
    for r in v.iter_mut().take(8) {
        r.2 = r.1.max(series(r.0));
    }
    v
}

/// Vorschlag aus der Rangliste, ohne die Personen in `used` (z. B. schon auf demselben Bild).
/// Abstand zur zweitbesten (noch möglichen) Person nach dem Bild allein; die Serie hebt nur
/// den Score.
pub fn pick_person(ranked: &[Ranked], used: impl Fn(i64) -> bool, p: &SuggestParams) -> Option<(i64, f32)> {
    let mut it = ranked.iter().filter(|r| !used(r.0));
    let &(id, s, s_all) = it.next()?;
    let second = it.next().map(|r| r.1).unwrap_or(-1.0);
    (s_all >= p.min_score && s - second >= p.margin).then_some((id, s_all))
}

/// Vorschläge für die Gesichter eines Bildes: jede Person höchstens einmal, Personen in
/// `confirmed` (dort schon bestätigt) gar nicht. Ein Gesicht bekommt immer nur seine
/// ähnlichste (nicht abgelehnte) Person. Passen mehrere Gesichter am besten zur selben Person,
/// bekommt sie das ähnlichste; die anderen bekommen **keinen** Vorschlag statt einer
/// Ersatzperson – gemessen an einer echten Library lag die zweitbeste Person dann nur in etwa
/// einem von fünf Fällen richtig. Erst wenn die beste Person abgelehnt ist (dann fehlt sie in
/// der Rangliste), kommt die nächste dran.
pub fn assign_photo(faces: &[Vec<Ranked>], confirmed: &HashSet<i64>, p: &SuggestParams) -> Vec<Option<(i64, f32)>> {
    let best: Vec<Option<(i64, f32)>> = faces.iter().map(|r| pick_person(r, |_| false, p).filter(|b| !confirmed.contains(&b.0))).collect();
    (0..best.len())
        .map(|i| {
            let (pid, s) = best[i]?;
            // ein ähnlicheres Gesicht (bei Gleichstand das frühere) hat dieselbe Person
            let beaten = best.iter().enumerate().any(|(j, b)| j != i && b.is_some_and(|(q, t)| q == pid && (t > s || (t == s && j < i))));
            (!beaten).then_some((pid, s))
        })
        .collect()
}

/// Dünnt eine Liste gleichmäßig auf höchstens `max` Einträge aus.
fn thin<T: Clone>(v: Vec<T>, max: usize) -> Vec<T> {
    if v.len() <= max || max == 0 {
        return v;
    }
    let step = v.len() as f64 / max as f64;
    (0..max).map(|i| v[(i as f64 * step) as usize].clone()).collect()
}

// ---------------------------------------------------------------------------
// Gruppierung unbekannter Gesichter (rein)
// ---------------------------------------------------------------------------

/// Gruppiert normierte Vektoren: Jedes Gesicht kommt zur Gruppe mit dem ähnlichsten
/// Schwerpunkt (ab `threshold`), sonst in eine neue; danach werden Gruppen mit
/// ähnlichen Schwerpunkten zusammengefasst. Ergebnis: Indizes, größte Gruppe zuerst.
pub fn cluster(embs: &[Vec<f32>], threshold: f32) -> Vec<Vec<usize>> {
    struct C {
        sum: Vec<f32>,
        centroid: Vec<f32>,
        members: Vec<usize>,
    }
    let mut cs: Vec<C> = Vec::new();
    for (i, e) in embs.iter().enumerate() {
        let best = cs.iter().enumerate().map(|(ci, c)| (ci, dot(e, &c.centroid))).max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        match best {
            Some((ci, s)) if s >= threshold => {
                let c = &mut cs[ci];
                c.sum.iter_mut().zip(e).for_each(|(a, b)| *a += b);
                c.centroid = c.sum.clone();
                normalize(&mut c.centroid);
                c.members.push(i);
            }
            _ => cs.push(C { sum: e.clone(), centroid: e.clone(), members: vec![i] }),
        }
    }
    // Zusammenfassen, solange sich zwei Schwerpunkte ähnlich genug sind
    loop {
        let mut best: Option<(usize, usize, f32)> = None;
        for a in 0..cs.len() {
            for b in a + 1..cs.len() {
                let s = dot(&cs[a].centroid, &cs[b].centroid);
                if s >= threshold && best.is_none_or(|(_, _, bs)| s > bs) {
                    best = Some((a, b, s));
                }
            }
        }
        let Some((a, b, _)) = best else { break };
        let cb = cs.remove(b);
        let ca = &mut cs[a];
        ca.sum.iter_mut().zip(&cb.sum).for_each(|(x, y)| *x += y);
        ca.centroid = ca.sum.clone();
        normalize(&mut ca.centroid);
        ca.members.extend(cb.members);
    }
    let mut out: Vec<Vec<usize>> = cs.into_iter().map(|c| c.members).collect();
    for m in &mut out {
        m.sort_unstable();
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
    out
}

/// Schwelle für die Gruppierung unbekannter Gesichter.
pub const CLUSTER_THRESHOLD: f32 = 0.45;

// ---------------------------------------------------------------------------
// Datenbank: Lesen
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Face {
    pub id: i64,
    pub path: PathBuf,
    pub folder: PathBuf,
    pub stem: String,
    pub bx: FaceBox,
    pub score: f32,
    pub person_id: Option<i64>,
    pub state: String,
    pub suggested_id: Option<i64>,
    pub suggested_score: Option<f32>,
    pub source: String,
    /// Kopfdrehung in Grad (0 = frontal, 90 = Profil), siehe [`estimate_yaw`]
    pub yaw: Option<f32>,
}

const FACE_COLS: &str = "f.id, f.path, f.folder, f.stem, f.x, f.y, f.w, f.h, f.score, f.person_id, f.state, f.suggested_id, f.suggested_score, f.source, f.yaw";

fn face_row(r: &rusqlite::Row) -> rusqlite::Result<Face> {
    Ok(Face {
        id: r.get(0)?,
        path: PathBuf::from(r.get::<_, String>(1)?),
        folder: PathBuf::from(r.get::<_, String>(2)?),
        stem: r.get(3)?,
        bx: FaceBox { x: r.get::<_, f64>(4)? as f32, y: r.get::<_, f64>(5)? as f32, w: r.get::<_, f64>(6)? as f32, h: r.get::<_, f64>(7)? as f32 },
        score: r.get::<_, f64>(8)? as f32,
        person_id: r.get(9)?,
        state: r.get(10)?,
        suggested_id: r.get(11)?,
        suggested_score: r.get::<_, Option<f64>>(12)?.map(|v| v as f32),
        source: r.get(13)?,
        yaw: r.get::<_, Option<f64>>(14)?.map(|v| v as f32),
    })
}

fn query_faces(lib: &Library, cond: &str, args: impl rusqlite::Params) -> Result<Vec<Face>> {
    let mut st = lib.conn.prepare(&format!("SELECT {FACE_COLS} FROM faces f WHERE {cond}"))?;
    let rows = st.query_map(args, face_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub id: i64,
    pub name: String,
    /// Zusätzliche Stichwörter (durch Komma getrennt gespeichert)
    pub keywords: Vec<String>,
    pub ignored: bool,
    /// Bestätigte Gesichter
    pub faces: i64,
    /// Offene Vorschläge
    pub suggested: i64,
    /// Gesicht für das Personenbild (gewähltes, sonst bestes bestätigtes Gesicht)
    pub cover: Option<Face>,
    /// Vom Benutzer gewähltes Personenbild (Gesichts-ID)
    pub cover_set: Option<i64>,
    /// Ordner, in dem die Person steht (None = ohne Ordner)
    pub folder: Option<i64>,
    /// Ausgeblendet (siehe [`crate::hidden`])
    pub hidden: bool,
}

/// SQL: Gesicht `f` gehört keiner (bzw. ist keiner vorgeschlagenen) ausgeblendeten Person,
/// außer bei [`crate::hidden::revealed`].
fn face_person_visible(f: &str) -> String {
    if crate::hidden::revealed() {
        "1".into()
    } else {
        format!(
            "NOT EXISTS (SELECT 1 FROM persons sq WHERE sq.secret = 1
                         AND (sq.id = {f}.person_id OR (sq.id = {f}.suggested_id AND {f}.state = 'suggested')))"
        )
    }
}

/// Ordner zum Gruppieren von Personen (z. B. „Familie“).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonFolder {
    pub id: i64,
    pub name: String,
}

/// Alle Personen-Ordner in Anzeigereihenfolge.
pub fn person_folders(lib: &Library) -> Result<Vec<PersonFolder>> {
    let mut st = lib.conn.prepare("SELECT id, name FROM person_folders ORDER BY sort, name COLLATE NOCASE")?;
    let rows = st.query_map([], |r| Ok(PersonFolder { id: r.get(0)?, name: r.get(1)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn folder_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() {
        bail!("Name fehlt");
    }
    Ok(name)
}

/// Legt einen Ordner an (am Ende der Liste) und gibt seine ID zurück.
pub fn create_person_folder(lib: &Library, name: &str) -> Result<i64> {
    let name = folder_name(name)?;
    let exists: i64 = lib.conn.query_row("SELECT COUNT(*) FROM person_folders WHERE name = ?1", [name], |r| r.get(0))?;
    if exists > 0 {
        bail!("Den Ordner „{name}“ gibt es schon");
    }
    lib.conn.execute(
        "INSERT INTO person_folders (name, sort) VALUES (?1, (SELECT COALESCE(MAX(sort), 0) + 1 FROM person_folders))",
        [name],
    )?;
    Ok(lib.conn.last_insert_rowid())
}

pub fn rename_person_folder(lib: &Library, id: i64, name: &str) -> Result<()> {
    let name = folder_name(name)?;
    let other: Option<i64> = lib
        .conn
        .query_row("SELECT id FROM person_folders WHERE name = ?1", [name], |r| r.get(0))
        .optional()?;
    if other.is_some_and(|o| o != id) {
        bail!("Den Ordner „{name}“ gibt es schon");
    }
    lib.conn.execute("UPDATE person_folders SET name = ?2 WHERE id = ?1", params![id, name])?;
    Ok(())
}

/// Löscht den Ordner; seine Personen bleiben erhalten (dann ohne Ordner).
pub fn delete_person_folder(lib: &Library, id: i64) -> Result<()> {
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("UPDATE persons SET folder_id = NULL WHERE folder_id = ?1", [id])?;
    tx.execute("DELETE FROM person_folders WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

/// Person in einen Ordner verschieben (`None` = ohne Ordner), ans Ende des Ordners.
pub fn set_person_folder(lib: &Library, person: i64, folder: Option<i64>) -> Result<()> {
    move_person(lib, person, folder, None)
}

/// Person in `folder` einordnen, vor die Person `before` (None = ans Ende).
/// Die Personen des Ordners werden dabei neu durchnummeriert.
pub fn move_person(lib: &Library, person: i64, folder: Option<i64>, before: Option<i64>) -> Result<()> {
    if let Some(f) = folder {
        let ok: i64 = lib.conn.query_row("SELECT COUNT(*) FROM person_folders WHERE id = ?1", [f], |r| r.get(0))?;
        if ok == 0 {
            bail!("Ordner gibt es nicht mehr");
        }
    }
    // Bisherige Reihenfolge im Zielordner (wie in `persons`), ohne die verschobene Person
    let mut st = lib.conn.prepare(
        "SELECT p.id FROM persons p
         WHERE (SELECT d.id FROM person_folders d WHERE d.id = p.folder_id) IS ?1 AND p.id != ?2
         ORDER BY p.sort, p.name COLLATE NOCASE",
    )?;
    let mut order: Vec<i64> = st.query_map(params![folder, person], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let at = before.and_then(|b| order.iter().position(|&id| id == b)).unwrap_or(order.len());
    order.insert(at, person);
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("UPDATE persons SET folder_id = ?2 WHERE id = ?1", params![person, folder])?;
    for (i, id) in order.iter().enumerate() {
        tx.execute("UPDATE persons SET sort = ?2 WHERE id = ?1", params![id, i as i64 + 1])?;
    }
    tx.commit()?;
    Ok(())
}

/// Ordner vor den Ordner `before` verschieben (None = ans Ende).
pub fn move_person_folder(lib: &Library, id: i64, before: Option<i64>) -> Result<()> {
    let mut order: Vec<i64> = person_folders(lib)?.into_iter().map(|f| f.id).filter(|&f| f != id).collect();
    let at = before.and_then(|b| order.iter().position(|&f| f == b)).unwrap_or(order.len());
    order.insert(at, id);
    let tx = lib.conn.unchecked_transaction()?;
    for (i, f) in order.iter().enumerate() {
        tx.execute("UPDATE person_folders SET sort = ?2 WHERE id = ?1", params![f, i as i64 + 1])?;
    }
    tx.commit()?;
    Ok(())
}

pub fn split_keywords(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in s.split([',', ';']).map(str::trim).filter(|k| !k.is_empty()) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(k)) {
            out.push(k.to_string());
        }
    }
    out
}

/// Alle Personen mit Zählern und Titelbild, nach Name sortiert.
pub fn persons(lib: &Library) -> Result<Vec<Person>> {
    // Ausgeblendete Personen fehlen, Aufnahmen in ausgeblendeten Ordnern
    // zählen nicht mit. Zählungen und Personenbilder je in einer Abfrage über alle
    // Gesichter (die Sichtbarkeitsprüfung je Gesicht nur einmal, nicht je Person).
    let pv = crate::hidden::person_visible("p");
    // NSFW-markierte Aufnahmen bei „NSFW ausblenden“ weder zählen noch als Personenbild
    let fv = format!("{} AND {}", crate::hidden::visible_sql("f"), crate::nsfw::visible_sql("f"));
    let mut confirmed: HashMap<i64, i64> = HashMap::new();
    let mut suggested: HashMap<i64, i64> = HashMap::new();
    // bestes Gesicht je Person: mit Merkmalsvektor vor ohne, dann größtes
    let mut best: HashMap<i64, (bool, f64, i64)> = HashMap::new();
    let mut visible_confirmed: HashSet<i64> = HashSet::new();
    {
        let mut st = lib.conn.prepare(&format!(
            "SELECT f.id, f.person_id, f.embedding IS NOT NULL, f.w * f.h FROM faces f
             WHERE f.state = 'confirmed' AND f.person_id IS NOT NULL AND {fv}"
        ))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (id, pid, emb, area): (i64, i64, bool, f64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            *confirmed.entry(pid).or_default() += 1;
            visible_confirmed.insert(id);
            let cand = (emb, area, id);
            let e = best.entry(pid).or_insert(cand);
            if (cand.0, cand.1) > (e.0, e.1) {
                *e = cand;
            }
        }
    }
    {
        let mut st = lib.conn.prepare(&format!(
            "SELECT f.suggested_id, COUNT(*) FROM faces f WHERE f.state = 'suggested' AND f.suggested_id IS NOT NULL AND {fv} GROUP BY f.suggested_id"
        ))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            suggested.insert(r.get(0)?, r.get(1)?);
        }
    }
    let mut st = lib.conn.prepare(&format!(
        "SELECT p.id, p.name, p.keywords, p.ignored, p.cover_face,
                (SELECT d.id FROM person_folders d WHERE d.id = p.folder_id),
                p.secret,
                (SELECT f.person_id FROM faces f WHERE f.id = p.cover_face AND f.state = 'confirmed')
         FROM persons p WHERE {pv} ORDER BY p.sort, p.name COLLATE NOCASE",
    ))?;
    let rows = st.query_map([], |r| {
        let id: i64 = r.get(0)?;
        let cover_set: Option<i64> = r.get(4)?;
        let cover_owner: Option<i64> = r.get(7)?;
        Ok((
            Person {
                id,
                name: r.get(1)?,
                keywords: split_keywords(&r.get::<_, String>(2)?),
                ignored: r.get::<_, i64>(3)? != 0,
                faces: confirmed.get(&id).copied().unwrap_or(0),
                suggested: suggested.get(&id).copied().unwrap_or(0),
                cover: None,
                cover_set,
                folder: r.get(5)?,
                hidden: r.get::<_, i64>(6)? != 0,
            },
            cover_set
                .filter(|f| cover_owner == Some(id) && visible_confirmed.contains(f))
                .or_else(|| best.get(&id).map(|b| b.2)),
        ))
    })?;
    let list: Vec<(Person, Option<i64>)> = rows.collect::<Result<_, _>>()?;
    let mut out = Vec::with_capacity(list.len());
    for (mut p, cover) in list {
        if let Some(fid) = cover {
            p.cover = face(lib, fid)?;
        }
        out.push(p);
    }
    Ok(out)
}

pub fn face(lib: &Library, id: i64) -> Result<Option<Face>> {
    Ok(query_faces(lib, "f.id = ?1", [id])?.into_iter().next())
}

/// Reihenfolge der Fotos einer Person im Tab „Personen“.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum PersonOrder {
    /// Aufnahmedatum, neueste zuerst
    #[default]
    Newest,
    /// Aufnahmedatum, älteste zuerst (z. B. Kinder beim Großwerden)
    Oldest,
    /// Nach Ordner und Dateiname
    Folder,
}

/// Bestätigte Gesichter einer Person mit dem Aufnahmedatum ihrer Aufnahme (ISO, lokale Kamerazeit).
/// Ohne EXIF-Datum zählt das Änderungsdatum der Datei; Aufnahmen ganz ohne Datum stehen am Ende.
pub fn faces_of_person(lib: &Library, person: i64, order: PersonOrder) -> Result<Vec<(Face, Option<String>)>> {
    // Frühestes Datum der Dateien einer Aufnahme (RAW + JPG gehören zusammen)
    let date = "(SELECT COALESCE(MIN(x.taken), strftime('%Y-%m-%dT%H:%M:%S', MIN(x.mtime), 'unixepoch', 'localtime'))
                 FROM files x WHERE x.folder = f.folder AND x.stem = f.stem)";
    let by = match order {
        PersonOrder::Newest => "d IS NULL, d DESC, f.folder DESC, f.stem DESC",
        PersonOrder::Oldest => "d IS NULL, d ASC, f.folder ASC, f.stem ASC",
        PersonOrder::Folder => "f.folder DESC, f.stem DESC",
    };
    let sql = format!(
        "SELECT {FACE_COLS}, {date} AS d FROM faces f
         WHERE f.person_id = ?1 AND f.state = 'confirmed' AND {} AND {} ORDER BY {by}",
        crate::hidden::visible_sql("f"),
        crate::nsfw::visible_sql("f")
    );
    let mut st = lib.conn.prepare(&sql)?;
    let rows = st.query_map([person], |r| Ok((face_row(r)?, r.get::<_, Option<String>>(15)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Bestes Foto einer Person in einem Monat („Best of“).
#[derive(Debug, Clone)]
pub struct BestOf {
    /// `JJJJ-MM`
    pub month: String,
    pub face: Face,
    /// Aufnahmezeit des gewählten Fotos (`JJJJ-MM-TTTHH:MM:SS`)
    pub taken: String,
    /// Fotos der Person in diesem Monat
    pub photos: usize,
}

/// Wert eines Fotos für „Best of“: erst nicht abgelehnt/nicht zum Löschen vorgemerkt, dann
/// Pick, dann Sterne, dann Bildqualität (KI-Wert, sonst Messung, sonst neutral 50) plus
/// Gesichtsgröße und frontale Kopfhaltung – ein großes, scharfes, frontales Gesicht gewinnt.
fn best_of_key(pick: i64, rating: i64, to_delete: bool, ai: Option<f64>, classic: Option<f64>, f: &Face) -> (bool, bool, i64, i64) {
    let usable = !to_delete && crate::xmp::Pick::from_i64(pick) != crate::xmp::Pick::Rejected;
    let quality = ai.or(classic).unwrap_or(50.0).clamp(0.0, 100.0);
    let size = (f.bx.w.max(f.bx.h) as f64 / 0.25).min(1.0) * 30.0;
    let frontal = (1.0 - f.yaw.unwrap_or(30.0).abs() as f64 / 90.0).clamp(0.0, 1.0) * 10.0;
    (usable, crate::xmp::Pick::from_i64(pick) == crate::xmp::Pick::Accepted, rating, ((quality + size + frontal) * 100.0) as i64)
}

/// Je Aufnahmemonat das beste Foto einer Person ([`best_of_key`]), ältester Monat zuerst.
/// Fotos ohne Datum fallen weg; ausgeblendete und (bei „NSFW ausblenden“) NSFW-Fotos auch.
pub fn best_per_month(lib: &Library, person: i64) -> Result<Vec<BestOf>> {
    best_per_month_with(lib, person, crate::hidden::revealed())
}

/// Wie [`best_per_month`]; `reveal` = ausgeblendete Aufnahmen mit berücksichtigen (MCP: nie).
pub fn best_per_month_with(lib: &Library, person: i64, reveal: bool) -> Result<Vec<BestOf>> {
    crate::quality::ensure_table(&lib.conn)?;
    crate::quality_ai::ensure_table(&lib.conn)?;
    let date = "(SELECT COALESCE(MIN(x.taken), strftime('%Y-%m-%dT%H:%M:%S', MIN(x.mtime), 'unixepoch', 'localtime'))
                 FROM files x WHERE x.folder = f.folder AND x.stem = f.stem)";
    let sql = format!(
        "SELECT {FACE_COLS}, {date} AS d, IFNULL(l.pick, 0), IFNULL(l.rating, 0), IFNULL(l.to_delete, 0), qa.score, q.score
         FROM faces f
         LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         LEFT JOIN quality_ai qa ON qa.folder = f.folder AND qa.stem = f.stem
         LEFT JOIN quality q ON q.folder = f.folder AND q.stem = f.stem
         WHERE f.person_id = ?1 AND f.state = 'confirmed' AND {} AND {}",
        crate::hidden::group_visible_sql("f", reveal),
        crate::nsfw::visible_sql("f")
    );
    let mut st = lib.conn.prepare(&sql)?;
    let rows = st.query_map([person], |r| {
        let f = face_row(r)?;
        let d: Option<String> = r.get(15)?;
        let key = best_of_key(r.get(16)?, r.get(17)?, r.get::<_, i64>(18)? != 0, r.get(19)?, r.get(20)?, &f);
        Ok((f, d, key))
    })?;
    // Monat → (bester Schlüssel, Gesicht, Datum, Fotos des Monats)
    let mut months: std::collections::BTreeMap<String, ((bool, bool, i64, i64), Face, String, std::collections::HashSet<String>)> = Default::default();
    for row in rows {
        let (f, d, key) = row?;
        let Some(d) = d.filter(|d| d.len() >= 7) else { continue };
        let month = d[..7].to_string();
        let shot = format!("{}|{}", f.folder.to_string_lossy().to_lowercase(), f.stem.to_lowercase());
        match months.get_mut(&month) {
            Some(m) => {
                m.3.insert(shot);
                // bei Gleichstand das frühere Foto (stabile Auswahl)
                if key > m.0 || (key == m.0 && d < m.2) {
                    *m = (key, f, d, std::mem::take(&mut m.3));
                }
            }
            None => {
                months.insert(month, (key, f, d, [shot].into_iter().collect()));
            }
        }
    }
    Ok(months.into_iter().map(|(month, (_, face, taken, shots))| BestOf { month, face, taken, photos: shots.len() }).collect())
}

/// Offene Vorschläge (optional nur für eine Person), beste zuerst.
pub fn suggestions(lib: &Library, person: Option<i64>) -> Result<Vec<Face>> {
    // Ausgeblendete Personen nie vorschlagen, ihre Vorschläge nicht zeigen
    let hide = format!("{} AND {} AND {}", crate::hidden::visible_sql("f"), face_person_visible("f"), crate::nsfw::visible_sql("f"));
    match person {
        Some(p) => query_faces(lib, &format!("f.state = 'suggested' AND f.suggested_id = ?1 AND {hide} ORDER BY f.suggested_score DESC"), [p]),
        None => query_faces(lib, &format!("f.state = 'suggested' AND {hide} ORDER BY f.suggested_id, f.suggested_score DESC"), []),
    }
}

/// Gesichter einer Aufnahme so, wie sie in der Datenbank stehen (ohne Rücksicht auf
/// ausgeblendete Personen; nur für interne Abgleiche).
pub fn faces_of_group_raw(lib: &Library, folder: &Path, stem: &str) -> Result<Vec<Face>> {
    query_faces(lib, "f.folder = ?1 AND f.stem = ?2 ORDER BY f.x", params![folder.to_string_lossy(), stem])
}

/// Gesichter einer Aufnahme.
pub fn faces_of_group(lib: &Library, folder: &Path, stem: &str) -> Result<Vec<Face>> {
    let mut list = faces_of_group_raw(lib, folder, stem)?;
    // Ausgeblendete Personen: Gesicht bleibt als erkannt markiert,
    // aber ohne Namen (bzw. ohne Vorschlag)
    if !crate::hidden::revealed() {
        let hidden: HashSet<i64> = {
            let mut st = lib.conn.prepare_cached("SELECT id FROM persons WHERE secret = 1")?;
            st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
        };
        for f in &mut list {
            if f.person_id.is_some_and(|p| hidden.contains(&p)) {
                f.person_id = None;
                f.suggested_id = None;
                f.suggested_score = None;
                f.state = STATE_HIDDEN.to_string();
            } else if f.state == STATE_SUGGESTED && f.suggested_id.is_some_and(|p| hidden.contains(&p)) {
                f.suggested_id = None;
                f.suggested_score = None;
                f.state = STATE_NEW.to_string();
            }
        }
    }
    Ok(list)
}

/// Eine Gruppe unbekannter Gesichter (ähnliche Merkmalsvektoren).
#[derive(Debug, Clone)]
pub struct Cluster {
    pub faces: Vec<Face>,
}

/// Was als Gesicht zählt. `min_size`: Anteil der längeren Rahmenseite am Bild (0..1, z. B.
/// 0,03 = 3 %); `min_score`: Sicherheit der Erkennung (0..1). 0 = keine Grenze.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Accept {
    pub min_size: f32,
    pub min_score: f32,
}

impl Accept {
    /// Empfohlene Mindestgröße: In einer echten Library waren bei 3 % gut ein Drittel der
    /// unbekannten Gesichter kleiner, aber nur etwa 2 % der bestätigten.
    pub const SUGGESTED_SIZE: f32 = 0.03;

    /// SQL-Bedingung für Gesichter, die zählen (Alias `f`): innerhalb der Grenzen oder von
    /// Hand freigegeben ([`keep_faces`]).
    pub(crate) fn sql(&self, f: &str) -> String {
        format!(
            "((MAX({f}.w, {f}.h) >= {} AND {f}.score >= {}) OR {f}.id IN (SELECT face_id FROM face_keep))",
            self.min_size.max(0.0),
            self.min_score.max(0.0)
        )
    }

    /// Zählt dieses Gesicht (Rahmen, Erkennungssicherheit)?
    pub fn accepts(&self, bx: &FaceBox, score: f32) -> bool {
        bx.w.max(bx.h) >= self.min_size && score >= self.min_score
    }
}

fn ensure_face_settings(lib: &Library) -> Result<()> {
    lib.conn.execute("CREATE TABLE IF NOT EXISTS face_settings (key TEXT PRIMARY KEY, value REAL NOT NULL)", [])?;
    // Gesichter, die trotz Grenzen zählen sollen (nur Anzeige-Einstellung; geht bei einer
    // neuen Gesichtersuche des Fotos verloren, dann einfach erneut freigeben)
    lib.conn.execute("CREATE TABLE IF NOT EXISTS face_keep (face_id INTEGER PRIMARY KEY)", [])?;
    Ok(())
}

/// Gesichter trotz Mindestgröße/-sicherheit zeigen („Trotzdem zeigen“).
pub fn keep_faces(lib: &Library, ids: &[i64]) -> Result<usize> {
    ensure_face_settings(lib)?;
    let mut n = 0;
    for id in ids {
        n += lib.conn.execute("INSERT OR IGNORE INTO face_keep (face_id) VALUES (?1)", [id])?;
    }
    Ok(n)
}

/// Gespeicherte Grenzen (ohne Eintrag: keine).
pub fn accept(lib: &Library) -> Accept {
    let get = |k: &str| -> f32 {
        lib.conn.query_row("SELECT value FROM face_settings WHERE key = ?1", [k], |r| r.get::<_, f64>(0)).map(|v| v as f32).unwrap_or(0.0)
    };
    if ensure_face_settings(lib).is_err() {
        return Accept::default();
    }
    Accept { min_size: get("min_size").clamp(0.0, 1.0), min_score: get("min_score").clamp(0.0, 1.0) }
}

/// Grenzen speichern (gelten sofort für alle Programme).
pub fn set_accept(lib: &Library, a: Accept) -> Result<()> {
    ensure_face_settings(lib)?;
    for (k, v) in [("min_size", a.min_size), ("min_score", a.min_score)] {
        lib.conn.execute("INSERT INTO face_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2", params![k, v.clamp(0.0, 1.0) as f64])?;
    }
    Ok(())
}

/// Wie viele offene Gesichter (ohne Person, nicht ignoriert) `a` ausblenden würde.
pub fn count_not_accepted(lib: &Library, a: &Accept) -> Result<i64> {
    ensure_face_settings(lib)?;
    Ok(lib.conn.query_row(
        &format!("SELECT COUNT(*) FROM faces f WHERE f.person_id IS NULL AND f.state IN ('new', 'suggested') AND NOT {}", a.sql("f")),
        [],
        |r| r.get(0),
    )?)
}

/// Die offenen Gesichter, die `a` ausblenden würde – zum Prüfen der Grenzen. Größte und
/// sicherste zuerst (die knapp unter der Grenze sind die interessanten), höchstens `limit`.
pub fn not_accepted_faces(lib: &Library, a: &Accept, limit: usize) -> Result<Vec<Face>> {
    ensure_face_settings(lib)?;
    let mut st = lib.conn.prepare(&format!(
        "SELECT {FACE_COLS} FROM faces f WHERE f.person_id IS NULL AND f.state IN ('new', 'suggested') AND {} AND {} AND NOT {}
         ORDER BY MAX(f.w, f.h) DESC, f.score DESC LIMIT ?1",
        crate::hidden::visible_sql("f"),
        crate::nsfw::visible_sql("f"),
        a.sql("f")
    ))?;
    let rows = st.query_map([limit as i64], face_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Anzahl der Gesichter ohne Namen (nicht ignoriert, innerhalb der Grenzen von [`Accept`])
/// je Aufnahme, Schlüssel (Ordner, Stamm) klein geschrieben – für die Markierung in der Galerie.
pub fn unnamed_per_group(lib: &Library) -> Result<HashMap<(String, String), u32>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT lower(f.folder), lower(f.stem), COUNT(*) FROM faces f
         WHERE f.person_id IS NULL AND f.state IN ('new', 'suggested') AND {} GROUP BY 1, 2",
        accept(lib).sql("f")
    ))?;
    let rows = st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?), r.get::<_, u32>(2)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Unbekannte Gesichter (ohne Person, nicht ignoriert, ohne Vorschlag) gruppiert, größte
/// Gruppe zuerst. Gesichter ohne Merkmalsvektor bilden jeweils eine eigene Gruppe.
pub fn unknown_clusters(lib: &Library) -> Result<Vec<Cluster>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT {FACE_COLS}, f.embedding FROM faces f WHERE f.state = 'new' AND f.person_id IS NULL AND {} AND {} AND {} ORDER BY f.folder, f.stem, f.x",
        crate::hidden::visible_sql("f"),
        crate::nsfw::visible_sql("f"),
        accept(lib).sql("f")
    ))?;
    let rows = st.query_map([], |r| Ok((face_row(r)?, r.get::<_, Option<Vec<u8>>>(15)?)))?;
    let mut with: Vec<(Face, Vec<f32>)> = Vec::new();
    let mut without: Vec<Face> = Vec::new();
    for row in rows {
        let (f, e) = row?;
        match e {
            Some(b) if b.len() >= 16 => {
                let mut v = blob_to_emb(&b);
                normalize(&mut v);
                with.push((f, v));
            }
            _ => without.push(f),
        }
    }
    let embs: Vec<Vec<f32>> = with.iter().map(|(_, e)| e.clone()).collect();
    let mut out: Vec<Cluster> = cluster(&embs, CLUSTER_THRESHOLD)
        .into_iter()
        .map(|idx| Cluster { faces: idx.into_iter().map(|i| with[i].0.clone()).collect() })
        .collect();
    out.extend(without.into_iter().map(|f| Cluster { faces: vec![f] }));
    Ok(out)
}

/// Reihenfolge nach Ähnlichkeit, ohne sichtbare Gruppen: Ähnliche Gesichter stehen
/// nebeneinander. Grob vorsortiert über Schwerpunkte (ein Durchlauf), innerhalb einer
/// Gruppe als Kette „jeweils das ähnlichste nächste“, Gruppen ebenso aneinandergereiht.
pub fn similarity_order(embs: &[Vec<f32>]) -> Vec<usize> {
    const T: f32 = 0.5;
    struct B {
        sum: Vec<f32>,
        c: Vec<f32>,
        m: Vec<usize>,
    }
    let cmp = |a: &(usize, f32), b: &(usize, f32)| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal);
    let mut bs: Vec<B> = Vec::new();
    for (i, e) in embs.iter().enumerate() {
        match bs.iter().enumerate().map(|(bi, b)| (bi, dot(e, &b.c))).max_by(cmp) {
            Some((bi, s)) if s >= T => {
                let b = &mut bs[bi];
                b.sum.iter_mut().zip(e).for_each(|(a, x)| *a += x);
                b.c = b.sum.clone();
                normalize(&mut b.c);
                b.m.push(i);
            }
            _ => bs.push(B { sum: e.clone(), c: e.clone(), m: vec![i] }),
        }
    }
    // Gruppen aneinanderreihen: größte zuerst, dann jeweils die ähnlichste
    let mut order_b: Vec<usize> = (0..bs.len()).collect();
    order_b.sort_by(|a, b| bs[*b].m.len().cmp(&bs[*a].m.len()).then(a.cmp(b)));
    if bs.len() > 1 && bs.len() <= 3000 {
        let mut left: Vec<usize> = order_b[1..].to_vec();
        let mut chain = vec![order_b[0]];
        while !left.is_empty() {
            let cur = &bs[*chain.last().unwrap()].c;
            let (pos, _) = left.iter().enumerate().map(|(p, &b)| (p, dot(cur, &bs[b].c))).max_by(cmp).unwrap();
            chain.push(left.swap_remove(pos));
        }
        order_b = chain;
    }
    let mut out = Vec::with_capacity(embs.len());
    for bi in order_b {
        let b = &bs[bi];
        let mut rest: Vec<usize> = b.m.clone();
        // Anfang: das Gesicht, das dem Schwerpunkt am nächsten ist
        rest.sort_by(|x, y| dot(&embs[*y], &b.c).partial_cmp(&dot(&embs[*x], &b.c)).unwrap_or(std::cmp::Ordering::Equal));
        if rest.len() > 1500 {
            out.extend(rest);
            continue;
        }
        let mut cur = rest.remove(0);
        out.push(cur);
        while !rest.is_empty() {
            let (pos, _) = rest.iter().enumerate().map(|(p, &j)| (p, dot(&embs[cur], &embs[j]))).max_by(cmp).unwrap();
            cur = rest.remove(pos);
            out.push(cur);
        }
    }
    out
}

/// Unbekannte Gesichter (ohne Person, nicht ignoriert, ohne Vorschlag) nach Ähnlichkeit
/// sortiert; Gesichter ohne Merkmalsvektor am Ende.
pub fn unknown_faces(lib: &Library) -> Result<Vec<Face>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT {FACE_COLS}, f.embedding FROM faces f WHERE f.state = 'new' AND f.person_id IS NULL AND {} AND {} AND {} ORDER BY f.folder, f.stem, f.x",
        crate::hidden::visible_sql("f"),
        crate::nsfw::visible_sql("f"),
        accept(lib).sql("f")
    ))?;
    let rows = st.query_map([], |r| Ok((face_row(r)?, r.get::<_, Option<Vec<u8>>>(15)?)))?;
    let mut with: Vec<Face> = Vec::new();
    let mut embs: Vec<Vec<f32>> = Vec::new();
    let mut without: Vec<Face> = Vec::new();
    for row in rows {
        let (f, e) = row?;
        match e {
            Some(b) if b.len() >= 16 => {
                let mut v = blob_to_emb(&b);
                normalize(&mut v);
                with.push(f);
                embs.push(v);
            }
            _ => without.push(f),
        }
    }
    let mut out: Vec<Face> = similarity_order(&embs).into_iter().map(|i| with[i].clone()).collect();
    out.extend(without);
    Ok(out)
}

/// Bestätigte Gesichter je Person (nicht ausgeblendet), normiert und ausgedünnt.
pub fn person_examples(lib: &Library, max_examples: usize) -> Result<Vec<PersonExamples>> {
    let mut by_person: HashMap<i64, Vec<Vec<f32>>> = HashMap::new();
    let mut st = lib.conn.prepare(
        "SELECT f.person_id, f.embedding FROM faces f JOIN persons p ON p.id = f.person_id
         WHERE f.state = 'confirmed' AND p.ignored = 0 AND f.embedding IS NOT NULL",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    for row in rows {
        let (pid, b) = row?;
        let mut v = blob_to_emb(&b);
        if v.is_empty() {
            continue;
        }
        normalize(&mut v);
        by_person.entry(pid).or_default().push(v);
    }
    Ok(by_person.into_iter().map(|(person, embs)| PersonExamples { person, embs: thin(embs, max_examples) }).collect())
}

/// Merkmalsvektoren (normiert) der angegebenen Gesichter; Gesichter ohne Vektor fehlen.
pub fn embeddings(lib: &Library, ids: &[i64]) -> Result<Vec<Vec<f32>>> {
    let mut st = lib.conn.prepare("SELECT embedding FROM faces WHERE id = ?1 AND embedding IS NOT NULL")?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(b) = st.query_row([id], |r| r.get::<_, Vec<u8>>(0)).optional()?
            && b.len() >= 16
        {
            let mut v = blob_to_emb(&b);
            normalize(&mut v);
            out.push(v);
        }
    }
    Ok(out)
}

/// Personen nach Ähnlichkeit zu den Gesichtern (Mittel über die Gesichter), beste zuerst.
pub fn rank_persons(embs: &[Vec<f32>], persons: &[PersonExamples], k: usize) -> Vec<(i64, f32)> {
    if embs.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<(i64, f32)> = persons
        .iter()
        .filter(|p| !p.embs.is_empty())
        .map(|p| (p.person, embs.iter().map(|e| person_score(e, &p.embs, k.max(1))).sum::<f32>() / embs.len() as f32))
        .collect();
    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Aufnahmen (Ordner, Stamm), auf denen eine Person bestätigt ist.
pub fn groups_of_person(lib: &Library, person: i64) -> Result<Vec<(PathBuf, String)>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT DISTINCT f.folder, f.stem FROM faces f WHERE f.person_id = ?1 AND f.state = 'confirmed' AND {}",
        crate::hidden::visible_sql("f")
    ))?;
    let rows = st.query_map([person], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Aufnahmen der angegebenen Gesichter (ohne Doppelte).
pub fn groups_of_faces(lib: &Library, ids: &[i64]) -> Result<Vec<(PathBuf, String)>> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let mut seen = HashSet::new();
    let mut st = lib.conn.prepare("SELECT folder, stem FROM faces WHERE id = ?1")?;
    for id in ids {
        if let Some((f, s)) = st.query_row([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()?
            && seen.insert((f.to_lowercase(), s.to_lowercase()))
        {
            out.push((PathBuf::from(f), s));
        }
    }
    Ok(out)
}

/// Person mit diesem Namen, wie sie der Benutzer gerade sieht: nur sichtbare Personen (eine
/// sichtbare Person darf wie eine ausgeblendete heißen); bei [`crate::hidden::revealed`]
/// und gleichen Namen zuerst die ausgeblendete.
pub fn person_by_name(lib: &Library, name: &str) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT id FROM persons p WHERE name = ?1 AND {} ORDER BY secret DESC, id LIMIT 1",
        crate::hidden::person_visible("p")
    );
    Ok(lib.conn.query_row(&sql, [name.trim()], |r| r.get(0)).optional()?)
}

/// Person mit diesem Namen, auch ausgeblendete (gleiche Namen: zuerst die ausgeblendete,
/// damit ein Name aus einer Sidecar nie eine ausgeblendete Person sichtbar macht).
pub fn person_by_name_any(lib: &Library, name: &str) -> Result<Option<i64>> {
    Ok(lib
        .conn
        .query_row("SELECT id FROM persons WHERE name = ?1 ORDER BY secret DESC, id LIMIT 1", [name.trim()], |r| r.get(0))
        .optional()?)
}

pub fn person_name(lib: &Library, id: i64) -> Result<Option<String>> {
    Ok(lib.conn.query_row("SELECT name FROM persons WHERE id = ?1", [id], |r| r.get(0)).optional()?)
}

// ---------------------------------------------------------------------------
// Datenbank: Ändern (jeweils kurze Transaktionen)
// ---------------------------------------------------------------------------

/// Person anlegen oder vorhandene (gleicher Name, Groß-/Kleinschreibung egal) liefern.
pub fn get_or_create_person(lib: &Library, name: &str) -> Result<i64> {
    let name = name.trim();
    if name.is_empty() {
        bail!("Name fehlt");
    }
    if name.contains('|') {
        bail!("Der Name darf kein „|“ enthalten");
    }
    if let Some(id) = person_by_name(lib, name)? {
        return Ok(id);
    }
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    // Neue Personen ans Ende (der Personen ohne Ordner)
    lib.conn.execute(
        "INSERT INTO persons (name, created, sort) VALUES (?1, ?2, (SELECT COALESCE(MAX(sort), 0) + 1 FROM persons))",
        params![name, now],
    )?;
    Ok(lib.conn.last_insert_rowid())
}

/// Ordnet Gesichter einer Person zu (bestätigt). Gibt die betroffenen Aufnahmen zurück.
pub fn assign(lib: &Library, ids: &[i64], person: i64) -> Result<Vec<(PathBuf, String)>> {
    let tx = lib.conn.unchecked_transaction()?;
    for id in ids {
        tx.execute(
            "UPDATE faces SET person_id = ?2, state = 'confirmed', suggested_id = NULL, suggested_score = NULL WHERE id = ?1",
            params![id, person],
        )?;
        tx.execute("DELETE FROM face_rejections WHERE face_id = ?1 AND person_id = ?2", params![id, person])?;
    }
    tx.commit()?;
    groups_of_faces(lib, ids)
}

/// Benennt Gesichter: Person anlegen bzw. finden und zuordnen.
pub fn name_faces(lib: &Library, ids: &[i64], name: &str) -> Result<(i64, Vec<(PathBuf, String)>)> {
    let pid = get_or_create_person(lib, name)?;
    let groups = assign(lib, ids, pid)?;
    Ok((pid, groups))
}

/// Lehnt die vorgeschlagene Person ab (wird für dieses Gesicht nie wieder vorgeschlagen).
pub fn reject_suggestions(lib: &Library, ids: &[i64]) -> Result<()> {
    let tx = lib.conn.unchecked_transaction()?;
    for id in ids {
        tx.execute(
            "INSERT OR IGNORE INTO face_rejections (face_id, person_id)
             SELECT id, suggested_id FROM faces WHERE id = ?1 AND suggested_id IS NOT NULL",
            [id],
        )?;
        tx.execute(
            "UPDATE faces SET state = 'new', suggested_id = NULL, suggested_score = NULL WHERE id = ?1 AND state = 'suggested'",
            [id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Hebt eine bestätigte Zuordnung auf („ist nicht diese Person“); die Person wird für
/// dieses Gesicht nicht mehr vorgeschlagen. Gibt die betroffenen Aufnahmen zurück.
pub fn unassign(lib: &Library, ids: &[i64]) -> Result<Vec<(PathBuf, String)>> {
    let groups = groups_of_faces(lib, ids)?;
    let tx = lib.conn.unchecked_transaction()?;
    for id in ids {
        tx.execute("INSERT OR IGNORE INTO face_rejections (face_id, person_id) SELECT id, person_id FROM faces WHERE id = ?1 AND person_id IS NOT NULL", [id])?;
        tx.execute("UPDATE faces SET person_id = NULL, state = 'new', suggested_id = NULL, suggested_score = NULL WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(groups)
}

/// Gesichter ignorieren (kein Personenbezug, keine Vorschläge). Gibt die Aufnahmen zurück,
/// auf denen dabei eine bestätigte Person entfernt wurde.
pub fn ignore_faces(lib: &Library, ids: &[i64]) -> Result<Vec<(PathBuf, String)>> {
    let confirmed: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|id| lib.conn.query_row("SELECT state = 'confirmed' FROM faces WHERE id = ?1", [id], |r| r.get::<_, bool>(0)).unwrap_or(false))
        .collect();
    let groups = groups_of_faces(lib, &confirmed)?;
    let tx = lib.conn.unchecked_transaction()?;
    for id in ids {
        tx.execute("UPDATE faces SET person_id = NULL, state = 'ignored', suggested_id = NULL, suggested_score = NULL WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(groups)
}

/// Ignorieren aufheben.
pub fn unignore_faces(lib: &Library, ids: &[i64]) -> Result<()> {
    let tx = lib.conn.unchecked_transaction()?;
    for id in ids {
        tx.execute("UPDATE faces SET state = 'new' WHERE id = ?1 AND state = 'ignored'", [id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Person umbenennen. Gibt es den Namen schon (andere Person), schlägt das fehl –
/// dann ist [`merge_persons`] gemeint.
pub fn rename_person(lib: &Library, id: i64, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("Name fehlt");
    }
    if name.contains('|') {
        bail!("Der Name darf kein „|“ enthalten");
    }
    if let Some(other) = person_by_name(lib, name)?
        && other != id
    {
        bail!("„{name}“ gibt es schon – zum Zusammenführen „Zusammenführen mit …“ verwenden");
    }
    lib.conn.execute("UPDATE persons SET name = ?2 WHERE id = ?1", params![id, name])?;
    Ok(())
}

pub fn set_person_keywords(lib: &Library, id: i64, keywords: &[String]) -> Result<()> {
    lib.conn.execute("UPDATE persons SET keywords = ?2 WHERE id = ?1", params![id, keywords.join(", ")])?;
    Ok(())
}

/// Personenbild festlegen (ein bestätigtes Gesicht der Person) oder mit `None` zurück
/// auf „automatisch“ (größtes Gesicht).
pub fn set_person_cover(lib: &Library, person: i64, face: Option<i64>) -> Result<()> {
    if let Some(f) = face {
        let ok: bool = lib
            .conn
            .query_row("SELECT COUNT(*) FROM faces WHERE id = ?1 AND person_id = ?2 AND state = 'confirmed'", params![f, person], |r| r.get::<_, i64>(0))?
            > 0;
        if !ok {
            bail!("Das Gesicht gehört nicht (bestätigt) zu dieser Person");
        }
    }
    lib.conn.execute("UPDATE persons SET cover_face = ?2 WHERE id = ?1", params![person, face])?;
    Ok(())
}

/// Person ausblenden (keine Vorschläge mehr) bzw. wieder einblenden.
pub fn set_person_ignored(lib: &Library, id: i64, ignored: bool) -> Result<()> {
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("UPDATE persons SET ignored = ?2 WHERE id = ?1", params![id, ignored as i64])?;
    if ignored {
        tx.execute("UPDATE faces SET state = 'new', suggested_id = NULL, suggested_score = NULL WHERE state = 'suggested' AND suggested_id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Führt `from` in `into` zusammen (Gesichter, Ablehnungen, Stichwörter); `from` wird gelöscht.
/// Gibt die betroffenen Aufnahmen zurück.
pub fn merge_persons(lib: &Library, from: i64, into: i64) -> Result<Vec<(PathBuf, String)>> {
    if from == into {
        bail!("Person kann nicht mit sich selbst zusammengeführt werden");
    }
    let groups = groups_of_person(lib, from)?;
    let kw_from: String = lib.conn.query_row("SELECT keywords FROM persons WHERE id = ?1", [from], |r| r.get(0))?;
    let kw_into: String = lib.conn.query_row("SELECT keywords FROM persons WHERE id = ?1", [into], |r| r.get(0))?;
    let mut kws = split_keywords(&kw_into);
    for k in split_keywords(&kw_from) {
        if !kws.iter().any(|o| o.eq_ignore_ascii_case(&k)) {
            kws.push(k);
        }
    }
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("UPDATE faces SET person_id = ?2 WHERE person_id = ?1", params![from, into])?;
    tx.execute("UPDATE faces SET suggested_id = ?2 WHERE suggested_id = ?1", params![from, into])?;
    // Ablehnungen nicht übernehmen: Sie galten nur der alten Person; Gesichter, die
    // `into` bereits abgelehnt hatten, behalten ihre Ablehnung.
    tx.execute("DELETE FROM face_rejections WHERE person_id = ?1", [from])?;
    tx.execute("UPDATE persons SET keywords = ?2 WHERE id = ?1", params![into, kws.join(", ")])?;
    tx.execute("DELETE FROM persons WHERE id = ?1", [from])?;
    tx.commit()?;
    Ok(groups)
}

/// Person löschen; ihre Gesichter werden wieder unbekannt. Gibt die betroffenen Aufnahmen zurück.
pub fn delete_person(lib: &Library, id: i64) -> Result<Vec<(PathBuf, String)>> {
    let groups = groups_of_person(lib, id)?;
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("UPDATE faces SET person_id = NULL, state = 'new' WHERE person_id = ?1", [id])?;
    tx.execute("UPDATE faces SET suggested_id = NULL, suggested_score = NULL, state = 'new' WHERE suggested_id = ?1 AND state = 'suggested'", [id])?;
    tx.execute("DELETE FROM persons WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(groups)
}

/// Stand von Gesichtern und Personen vor einer Änderung – zum Rückgängigmachen
/// (Aktivitäten, [`crate::activity`]). Enthält die angegebenen Gesichter, alle Gesichter, die
/// auf die angegebenen Personen verweisen (bestätigt oder vorgeschlagen), die vollständigen
/// Personenzeilen und die Ablehnungen dieser Gesichter bzw. Personen.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    /// Personen: Spalte → Wert (alle Spalten, damit auch spätere Spalten mitkommen)
    pub persons: Vec<Vec<(String, serde_json::Value)>>,
    /// (Gesicht, Person, Zustand, Vorschlag, Vorschlagswert)
    pub faces: Vec<(i64, Option<i64>, String, Option<i64>, Option<f64>)>,
    /// Ablehnungen (Gesicht, Person)
    pub rejections: Vec<(i64, i64)>,
    pub person_ids: Vec<i64>,
    /// Personen, die erst durch die Änderung entstanden sind (beim Rückgängigmachen löschen,
    /// sofern ihnen dann kein Gesicht mehr gehört)
    #[serde(default)]
    pub created: Vec<i64>,
}

fn sql_to_json(v: rusqlite::types::Value) -> serde_json::Value {
    use rusqlite::types::Value;
    match v {
        Value::Null | Value::Blob(_) => serde_json::Value::Null,
        Value::Integer(i) => i.into(),
        Value::Real(f) => serde_json::Number::from_f64(f).map(serde_json::Value::Number).unwrap_or(serde_json::Value::Null),
        Value::Text(t) => t.into(),
    }
}

fn json_to_sql(v: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value;
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Integer(*b as i64),
        serde_json::Value::Number(n) => n.as_i64().map(Value::Integer).or_else(|| n.as_f64().map(Value::Real)).unwrap_or(Value::Null),
        serde_json::Value::String(t) => Value::Text(t.clone()),
        other => Value::Text(other.to_string()),
    }
}

/// Stand der Gesichter `face_ids` und Personen `person_ids` festhalten (vor einer Änderung).
pub fn snapshot(lib: &Library, face_ids: &[i64], person_ids: &[i64]) -> Result<Snapshot> {
    let mut snap = Snapshot { person_ids: person_ids.to_vec(), ..Default::default() };
    {
        let mut st = lib.conn.prepare("SELECT * FROM persons WHERE id = ?1")?;
        let cols: Vec<String> = st.column_names().iter().map(|c| c.to_string()).collect();
        for pid in person_ids {
            let row = st
                .query_row([pid], |r| (0..cols.len()).map(|i| Ok((cols[i].clone(), sql_to_json(r.get::<_, rusqlite::types::Value>(i)?)))).collect::<rusqlite::Result<Vec<_>>>())
                .optional()?;
            if let Some(row) = row {
                snap.persons.push(row);
            }
        }
    }
    let mut ids: Vec<i64> = face_ids.to_vec();
    {
        let mut st = lib.conn.prepare("SELECT id FROM faces WHERE person_id = ?1 OR suggested_id = ?1")?;
        for pid in person_ids {
            for id in st.query_map([pid], |r| r.get::<_, i64>(0))? {
                ids.push(id?);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    {
        let mut st = lib.conn.prepare("SELECT person_id, state, suggested_id, suggested_score FROM faces WHERE id = ?1")?;
        let mut rej = lib.conn.prepare("SELECT person_id FROM face_rejections WHERE face_id = ?1")?;
        for id in &ids {
            if let Some((p, state, sid, sc)) = st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()? {
                snap.faces.push((*id, p, state, sid, sc));
            }
            for p in rej.query_map([id], |r| r.get::<_, i64>(0))? {
                snap.rejections.push((*id, p?));
            }
        }
    }
    {
        let mut st = lib.conn.prepare("SELECT face_id FROM face_rejections WHERE person_id = ?1")?;
        for pid in person_ids {
            for f in st.query_map([pid], |r| r.get::<_, i64>(0))? {
                snap.rejections.push((f?, *pid));
            }
        }
    }
    snap.rejections.sort_unstable();
    snap.rejections.dedup();
    Ok(snap)
}

/// Stellt einen [`Snapshot`] wieder her (eine Transaktion). Gelöschte Personen entstehen mit
/// derselben ID neu, Gesichter bekommen Person und Zustand zurück, Ablehnungen wie vorher.
/// Gibt die Aufnahmen zurück, deren Sidecars neu zu schreiben sind, und die Stichwörter der
/// Personen vor dem Wiederherstellen (beim Schreiben entfernen; die alten kommen neu dazu).
pub fn restore(lib: &Library, snap: &Snapshot) -> Result<(Vec<(PathBuf, String)>, Vec<String>)> {
    let face_ids: Vec<i64> = snap.faces.iter().map(|f| f.0).collect();
    // Aufnahmen vorher und nachher: auch dort, wo eine Person jetzt (noch) steht
    let mut groups = groups_of_faces(lib, &face_ids)?;
    let mut remove: Vec<String> = Vec::new();
    for pid in snap.person_ids.iter().chain(&snap.created) {
        for g in groups_of_person(lib, *pid)? {
            if !groups.iter().any(|(f, s)| f == &g.0 && s.eq_ignore_ascii_case(&g.1)) {
                groups.push(g);
            }
        }
        if let Some(kw) = lib.conn.query_row("SELECT keywords FROM persons WHERE id = ?1", [pid], |r| r.get::<_, String>(0)).optional()? {
            remove.extend(split_keywords(&kw));
        }
    }
    let tx = lib.conn.unchecked_transaction()?;
    for row in &snap.persons {
        let Some(id) = row.iter().find(|(c, _)| c == "id").and_then(|(_, v)| v.as_i64()) else { continue };
        let exists: bool = tx.query_row("SELECT COUNT(*) FROM persons WHERE id = ?1", [id], |r| r.get::<_, i64>(0))? > 0;
        let cols: Vec<&str> = row.iter().map(|(c, _)| c.as_str()).collect();
        let vals: Vec<rusqlite::types::Value> = row.iter().map(|(_, v)| json_to_sql(v)).collect();
        // Spaltennamen kommen aus der eigenen Tabelle; trotzdem nur einfache Namen zulassen
        if cols.iter().any(|c| !c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')) {
            bail!("Ungültiger Spaltenname im Schnappschuss");
        }
        if exists {
            let set: Vec<String> = cols.iter().enumerate().filter(|(_, c)| **c != "id").map(|(i, c)| format!("{c} = ?{}", i + 1)).collect();
            let id_pos = cols.iter().position(|c| *c == "id").unwrap_or(0) + 1;
            tx.execute(&format!("UPDATE persons SET {} WHERE id = ?{id_pos}", set.join(", ")), rusqlite::params_from_iter(vals.iter()))?;
        } else {
            let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
            tx.execute(&format!("INSERT INTO persons ({}) VALUES ({})", cols.join(", "), marks.join(", ")), rusqlite::params_from_iter(vals.iter()))?;
        }
    }
    for (id, p, state, sid, sc) in &snap.faces {
        tx.execute(
            "UPDATE faces SET person_id = ?2, state = ?3, suggested_id = ?4, suggested_score = ?5 WHERE id = ?1",
            params![id, p, state, sid, sc],
        )?;
    }
    for id in &face_ids {
        tx.execute("DELETE FROM face_rejections WHERE face_id = ?1", [id])?;
    }
    for pid in &snap.person_ids {
        tx.execute("DELETE FROM face_rejections WHERE person_id = ?1", [pid])?;
    }
    for (f, p) in &snap.rejections {
        tx.execute("INSERT OR IGNORE INTO face_rejections (face_id, person_id) SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM faces WHERE id = ?1) AND EXISTS (SELECT 1 FROM persons WHERE id = ?2)", params![f, p])?;
    }
    for pid in &snap.created {
        if snap.person_ids.contains(pid) {
            continue;
        }
        let used: i64 = tx.query_row("SELECT COUNT(*) FROM faces WHERE person_id = ?1", [pid], |r| r.get(0))?;
        if used == 0 {
            tx.execute("DELETE FROM persons WHERE id = ?1", [pid])?;
        }
    }
    tx.commit()?;
    for g in groups_of_faces(lib, &face_ids)? {
        if !groups.iter().any(|(f, s)| f == &g.0 && s.eq_ignore_ascii_case(&g.1)) {
            groups.push(g);
        }
    }
    remove.sort();
    remove.dedup();
    Ok((groups, remove))
}

/// Berechnet die Vorschläge für alle nicht zugeordneten Gesichter neu.
/// Gibt die Anzahl der Vorschläge zurück.
pub fn refresh_suggestions(lib: &Library, p: &SuggestParams) -> Result<usize> {
    let persons = person_examples(lib, p.max_examples)?;
    let mut rejections: HashSet<(i64, i64)> = HashSet::new();
    {
        let mut st = lib.conn.prepare("SELECT face_id, person_id FROM face_rejections")?;
        for row in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            rejections.insert(row?);
        }
    }
    // (id, Vektor, alter Vorschlag, alter Score, unscharf, Ordner/Stamm klein, Datei klein)
    type Candidate = (i64, Vec<f32>, Option<i64>, Option<f64>, bool, (String, String), String);
    let candidates: Vec<Candidate> = {
        let mut st = lib.conn.prepare(
            &format!(
                "SELECT id, embedding, suggested_id, suggested_score, sharpness, w, lower(folder), lower(stem), lower(path), {} FROM faces f
                 WHERE person_id IS NULL AND state IN ('new', 'suggested') AND embedding IS NOT NULL",
                accept(lib).sql("f")
            ),
        )?;
        let rows = st.query_map([], |r| {
            // unscharf oder unter den Grenzen von „Was als Gesicht zählt“: kein Vorschlag
            let blurry = is_blurry(r.get::<_, Option<f64>>(4)?.map(|v| v as f32), r.get::<_, f64>(5)? as f32) || !r.get::<_, bool>(9)?;
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get(2)?,
                r.get(3)?,
                blurry,
                (r.get::<_, String>(6)?, r.get::<_, String>(7)?),
                r.get::<_, String>(8)?,
            ))
        })?;
        rows.filter_map(|r| r.ok())
            .map(|(id, b, s, sc, blurry, key, path)| {
                let mut v = blob_to_emb(&b);
                normalize(&mut v);
                (id, v, s, sc, blurry, key, path)
            })
            .collect()
    };
    // Schon bestätigte Personen je Bild: dort nicht noch einmal vorschlagen
    let mut confirmed: HashMap<String, HashSet<i64>> = HashMap::new();
    {
        let mut st = lib.conn.prepare("SELECT lower(path), person_id FROM faces WHERE person_id IS NOT NULL")?;
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (path, pid) = r?;
            confirmed.entry(path).or_default().insert(pid);
        }
    }
    let series = if p.series_secs > 0 { SeriesIndex::load(lib)? } else { SeriesIndex::default() };
    // Rangliste je Gesicht, nach Bild gruppiert
    let mut by_photo: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut ranked: Vec<Vec<Ranked>> = Vec::with_capacity(candidates.len());
    for (n, (id, emb, _, _, blurry, key, path)) in candidates.iter().enumerate() {
        // Ganz unscharfe kleine Gesichter (meist Leute im Hintergrund) nicht vorschlagen
        ranked.push(if *blurry {
            Vec::new()
        } else {
            ranked_persons(emb, &persons, |pid| rejections.contains(&(*id, pid)), p, |pid| series.best(key, emb, pid, p.series_secs))
        });
        by_photo.entry(path.as_str()).or_default().push(n);
    }
    let mut chosen: Vec<Option<(i64, f32)>> = vec![None; candidates.len()];
    let none = HashSet::new();
    for (path, idx) in &by_photo {
        let faces: Vec<Vec<Ranked>> = idx.iter().map(|&n| std::mem::take(&mut ranked[n])).collect();
        for (&n, best) in idx.iter().zip(assign_photo(&faces, confirmed.get(*path).unwrap_or(&none), p)) {
            chosen[n] = best;
        }
    }
    let mut updates: Vec<(i64, Option<(i64, f32)>)> = Vec::new();
    let mut count = 0;
    for ((id, _, old, old_score, _, _, _), best) in candidates.iter().zip(chosen) {
        count += best.is_some() as usize;
        let same = match (best, old) {
            (Some((pid, s)), Some(o)) => pid == *o && old_score.is_some_and(|os| (os as f32 - s).abs() < 1e-4),
            (None, None) => true,
            _ => false,
        };
        if !same {
            updates.push((*id, best));
        }
    }
    if !updates.is_empty() {
        let tx = lib.conn.unchecked_transaction()?;
        {
            let mut set = tx.prepare("UPDATE faces SET state = 'suggested', suggested_id = ?2, suggested_score = ?3 WHERE id = ?1 AND person_id IS NULL")?;
            let mut clear = tx.prepare("UPDATE faces SET state = 'new', suggested_id = NULL, suggested_score = NULL WHERE id = ?1 AND person_id IS NULL")?;
            for (id, best) in &updates {
                match best {
                    Some((pid, s)) => set.execute(params![id, pid, *s as f64])?,
                    None => clear.execute([id])?,
                };
            }
        }
        tx.commit()?;
    }
    Ok(count)
}

/// Bestätigte Gesichter je Ordner mit Aufnahmezeit – für den Serienbonus der Vorschläge.
#[derive(Default)]
struct SeriesIndex {
    /// Aufnahmezeit (Unix-Sekunden) je (Ordner, Stamm), klein geschrieben
    taken: HashMap<(String, String), i64>,
    /// Ordner (klein) → (Person, Stamm klein, Aufnahmezeit, Vektor normiert)
    confirmed: HashMap<String, Vec<(i64, String, i64, Vec<f32>)>>,
}

impl SeriesIndex {
    fn load(lib: &Library) -> Result<SeriesIndex> {
        let mut taken: HashMap<(String, String), i64> = HashMap::new();
        let mut st = lib.conn.prepare("SELECT lower(folder), lower(stem), MIN(taken) FROM files WHERE taken IS NOT NULL AND taken != '' GROUP BY 1, 2")?;
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (f, s, t) = r?;
            if let Some(ts) = parse_taken(&t) {
                taken.insert((f, s), ts);
            }
        }
        let mut confirmed: HashMap<String, Vec<(i64, String, i64, Vec<f32>)>> = HashMap::new();
        let mut st = lib.conn.prepare(
            "SELECT person_id, lower(folder), lower(stem), embedding FROM faces
             WHERE state = 'confirmed' AND person_id IS NOT NULL AND embedding IS NOT NULL",
        )?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?)))? {
            let (pid, folder, stem, b) = r?;
            let Some(&t) = taken.get(&(folder.clone(), stem.clone())) else { continue };
            let mut v = blob_to_emb(&b);
            if v.is_empty() {
                continue;
            }
            normalize(&mut v);
            confirmed.entry(folder).or_default().push((pid, stem, t, v));
        }
        Ok(SeriesIndex { taken, confirmed })
    }

    /// Ähnlichkeit zum ähnlichsten bestätigten Gesicht von `person` in derselben Serie
    /// (gleicher Ordner, andere Aufnahme, höchstens `secs` Sekunden Abstand); 0 = keins.
    fn best(&self, key: &(String, String), emb: &[f32], person: i64, secs: i64) -> f32 {
        let (Some(&t), Some(list)) = (self.taken.get(key), self.confirmed.get(&key.0)) else { return 0.0 };
        list.iter()
            .filter(|(pid, stem, tg, _)| *pid == person && *stem != key.1 && (tg - t).abs() <= secs)
            .map(|(_, _, _, v)| dot(emb, v))
            .fold(0.0, f32::max)
    }
}

/// Aufnahmezeit aus `files.taken` (ISO 8601, lokale Zeit) als Sekunden.
fn parse_taken(t: &str) -> Option<i64> {
    let t = t.get(..19).unwrap_or(t);
    chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S").ok().map(|d| d.and_utc().timestamp())
}

// ---------------------------------------------------------------------------
// Scans
// ---------------------------------------------------------------------------

/// Umfang eines Gesichter-Scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Ganze Library
    All,
    /// Ein Ordner (optional mit Unterordnern)
    Folder { path: PathBuf, recursive: bool },
}

impl Scope {
    /// Bezeichnung in der Oberflächensprache.
    pub fn label(&self) -> String {
        match self {
            Scope::All => crate::tr!("ganze Library").to_string(),
            Scope::Folder { path, recursive: true } => crate::tr!("{folder} (mit Unterordnern)", folder = path.display()),
            Scope::Folder { path, recursive: false } => path.display().to_string(),
        }
    }
}

/// Eine zu untersuchende Aufnahme.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// Analysierte Datei (JPG bevorzugt, sonst RAW mit eingebettetem JPEG)
    pub path: PathBuf,
    pub folder: PathBuf,
    pub stem: String,
    /// Änderungszeit laut Library (Unix-Sekunden)
    pub mtime: i64,
    /// Endungen aller Dateien der Aufnahme (für die Sidecars)
    pub exts: Vec<String>,
}

/// Aufnahmen im Umfang; je Aufnahme die beste Datei für die Erkennung.
pub fn scan_targets(lib: &Library, scope: &Scope) -> Result<Vec<Target>> {
    let (cond, args): (String, Vec<String>) = match scope {
        Scope::All => (String::new(), vec![]),
        Scope::Folder { path, recursive } => {
            let p = path.to_string_lossy().trim_end_matches('\\').to_string();
            if *recursive {
                let n = p.chars().count() + 1;
                (format!("AND (folder = ?1 OR lower(substr(folder, 1, {n})) = lower(?1 || '\\'))"), vec![p])
            } else {
                ("AND folder = ?1".to_string(), vec![p])
            }
        }
    };
    // Ausgeblendete Ordner/Alben und Ordner mit ausgeschalteter Gesichtserkennung nicht untersuchen
    ensure_excluded(lib)?;
    let sql = format!(
        "SELECT folder, stem, path, kind, ext, mtime FROM files f WHERE kind IN ('jpeg','raw','heif','png') {cond} AND {} AND {} ORDER BY folder DESC, stem",
        crate::hidden::visible_sql("f"),
        not_excluded_sql("f")
    );
    let mut st = lib.conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?))
    })?;
    let mut out: Vec<Target> = Vec::new();
    let mut index: HashMap<(String, String), (usize, u8)> = HashMap::new();
    for row in rows {
        let (folder, stem, path, kind, ext, mtime) = row?;
        let rank = match kind.as_str() {
            "jpeg" | "png" => 2,
            "raw" => 1,
            _ => 0,
        };
        let key = (folder.to_lowercase(), stem.to_lowercase());
        match index.get_mut(&key) {
            Some((i, r)) => {
                let t = &mut out[*i];
                if !t.exts.iter().any(|e| e.eq_ignore_ascii_case(&ext)) {
                    t.exts.push(ext);
                }
                if rank > *r {
                    *r = rank;
                    t.path = PathBuf::from(path);
                    t.mtime = mtime;
                }
            }
            None => {
                index.insert(key, (out.len(), rank));
                out.push(Target { path: PathBuf::from(path), folder: PathBuf::from(folder), stem, mtime, exts: vec![ext] });
            }
        }
    }
    // HEIF allein wird (noch) nicht unterstützt
    out.retain(|t| {
        let ext = t.path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        !matches!(crate::library::Kind::from_ext(&ext), crate::library::Kind::Heif)
    });
    Ok(out)
}

// ---------------------------------------------------------------------------
// Gesichtserkennung je Ordner ausschalten
// ---------------------------------------------------------------------------

fn ensure_excluded(lib: &Library) -> Result<()> {
    lib.conn.execute("CREATE TABLE IF NOT EXISTS face_excluded (folder TEXT PRIMARY KEY COLLATE NOCASE, since TEXT NOT NULL)", [])?;
    Ok(())
}

/// SQL-Bedingung: Ordner der Zeile `alias` (Spalte `folder`) liegt in keinem Ordner mit
/// ausgeschalteter Gesichtserkennung. Die Tabelle muss existieren ([`ensure_excluded`]).
fn not_excluded_sql(alias: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM face_excluded x WHERE {alias}.folder = x.folder OR lower(substr({alias}.folder, 1, length(x.folder) + 1)) = lower(x.folder || '\\'))"
    )
}

/// Bedingung für Gesichter, Pfade usw. unter `folder` (der Ordner selbst und Unterordner).
fn under_sql(col: &str) -> String {
    format!("({col} = ?1 OR lower(substr({col}, 1, length(?1) + 1)) = lower(?1 || '\\'))")
}

/// Ordner mit ausgeschalteter Gesichtserkennung (wie eingetragen).
pub fn excluded_folders(lib: &Library) -> Result<Vec<PathBuf>> {
    ensure_excluded(lib)?;
    let mut st = lib.conn.prepare("SELECT folder FROM face_excluded ORDER BY folder")?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(|r| r.ok()).map(PathBuf::from).collect())
}

/// Eingetragener Ordner, über den `folder` ausgeschaltet ist (er selbst oder ein Elternordner).
pub fn excluded_by<'a>(excluded: &'a [PathBuf], folder: &Path) -> Option<&'a PathBuf> {
    excluded.iter().find(|x| crate::library::path_under(folder, x))
}

/// Liegt `folder` in einem Ordner mit ausgeschalteter Gesichtserkennung?
pub fn is_excluded(lib: &Library, folder: &Path) -> Result<bool> {
    ensure_excluded(lib)?;
    let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
    Ok(lib.conn.query_row(&format!("SELECT NOT {} FROM (SELECT ?1 AS folder) f", not_excluded_sql("f")), [&f], |r| r.get::<_, bool>(0))?)
}

/// Gesichter der Library unter `folder`: (alle, mit Person bestätigt).
pub fn count_in_folder(lib: &Library, folder: &Path) -> Result<(i64, i64)> {
    let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
    Ok(lib.conn.query_row(
        &format!("SELECT COUNT(*), COALESCE(SUM(person_id IS NOT NULL AND state = 'confirmed'), 0) FROM faces WHERE {}", under_sql("folder")),
        [&f],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// Schaltet die Gesichtserkennung für `folder` samt Unterordnern aus: trägt ihn ein und
/// entfernt seine Gesichter (mit Ablehnungen) und Scan-Einträge aus der Library – als wäre er
/// nie untersucht worden. Sidecars bleiben unverändert. Gibt die Aufnahmen zurück, auf denen
/// Personen bestätigt waren (für [`crate::xmp_faces::strip_group`], falls die Regionen auch
/// aus den Sidecars sollen).
pub fn exclude_folder(lib: &Library, folder: &Path) -> Result<Vec<(PathBuf, String)>> {
    ensure_excluded(lib)?;
    let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
    let named: Vec<(PathBuf, String)> = {
        let mut st = lib.conn.prepare(&format!(
            "SELECT DISTINCT folder, stem FROM faces WHERE person_id IS NOT NULL AND state = 'confirmed' AND {}",
            under_sql("folder")
        ))?;
        let rows = st.query_map([&f], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get::<_, String>(1)?)))?;
        rows.filter_map(|r| r.ok()).collect()
    };
    let tx = lib.conn.unchecked_transaction()?;
    // Unterordner-Einträge gehen im neuen Eintrag auf
    tx.execute(&format!("DELETE FROM face_excluded WHERE {}", under_sql("folder")), [&f])?;
    tx.execute("INSERT INTO face_excluded (folder, since) VALUES (?1, datetime('now'))", [&f])?;
    tx.execute(&format!("DELETE FROM face_rejections WHERE face_id IN (SELECT id FROM faces WHERE {})", under_sql("folder")), [&f])?;
    let n = tx.execute(&format!("DELETE FROM faces WHERE {}", under_sql("folder")), [&f])?;
    // Scan-Einträge von Bildern und Sidecars, damit ein Wiedereinschalten alles neu liest
    tx.execute(&format!("DELETE FROM face_scans WHERE {}", under_sql("path")), [&f])?;
    tx.commit()?;
    log::info!("Gesichtserkennung aus: {f} ({n} Gesichter aus der Library entfernt)");
    Ok(named)
}

/// Schaltet die Gesichtserkennung für `folder` (und darin ausgeschaltete Unterordner) wieder
/// ein. Die nächste Gesichtersuche untersucht ihn neu und liest die Sidecar-Regionen wieder
/// ein. Gibt `false` zurück, wenn ein Elternordner ausgeschaltet bleibt.
pub fn include_folder(lib: &Library, folder: &Path) -> Result<bool> {
    ensure_excluded(lib)?;
    let f = folder.to_string_lossy().trim_end_matches('\\').to_string();
    lib.conn.execute(&format!("DELETE FROM face_excluded WHERE {}", under_sql("folder")), [&f])?;
    Ok(excluded_by(&excluded_folders(lib)?, folder).is_none())
}

/// Wurde die Datei mit diesem Stand (mtime) und Modell schon untersucht?
pub fn is_scanned(lib: &Library, path: &Path, mtime: i64, model: &str) -> Result<bool> {
    Ok(lib
        .conn
        .query_row("SELECT mtime = ?2 AND model = ?3 FROM face_scans WHERE path = ?1", params![path.to_string_lossy(), mtime, model], |r| r.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false))
}

/// Alle bereits erledigten Scans (Pfad klein geschrieben → (mtime, Modell)), um viele
/// Dateien ohne Einzelabfragen zu prüfen.
pub fn scanned_map(lib: &Library) -> Result<HashMap<String, (i64, String)>> {
    let mut st = lib.conn.prepare("SELECT path, mtime, model FROM face_scans")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), (r.get::<_, i64>(1)?, r.get::<_, String>(2)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Rein: Muss `t` (neu) untersucht werden?
pub fn needs_scan(scanned: &HashMap<String, (i64, String)>, t: &Target, model: &str) -> bool {
    scanned.get(&t.path.to_string_lossy().to_lowercase()).is_none_or(|(mt, m)| *mt != t.mtime || m != model)
}

/// Stand der Gesichtersuche je Ordner (nur dieser Ordner, ohne Unterordner):
/// Ordnerpfad klein geschrieben, ohne `\` am Ende → (Aufnahmen, davon mit `model` untersucht).
/// Gezählt wird wie bei der Suche selbst ([`scan_targets`], [`needs_scan`]).
pub fn scan_status(lib: &Library, model: &str) -> Result<HashMap<String, (u32, u32)>> {
    let scanned = scanned_map(lib)?;
    let mut out: HashMap<String, (u32, u32)> = HashMap::new();
    for t in scan_targets(lib, &Scope::All)? {
        let e = out.entry(t.folder.to_string_lossy().trim_end_matches('\\').to_lowercase()).or_default();
        e.0 += 1;
        if !needs_scan(&scanned, &t, model) {
            e.1 += 1;
        }
    }
    Ok(out)
}

/// Rein: [`scan_status`] samt Unterordnern aufsummiert (jeder Ordner zählt auch bei allen
/// übergeordneten Ordnern mit).
pub fn scan_status_recursive(direct: &HashMap<String, (u32, u32)>) -> HashMap<String, (u32, u32)> {
    let mut out: HashMap<String, (u32, u32)> = HashMap::new();
    for (folder, &(total, done)) in direct {
        let mut p = folder.as_str();
        loop {
            let e = out.entry(p.to_string()).or_default();
            e.0 += total;
            e.1 += done;
            match p.rfind(['\\', '/']) {
                Some(i) if i > 0 => p = &p[..i],
                _ => break,
            }
        }
    }
    out
}

pub fn record_scan(conn: &rusqlite::Connection, path: &Path, mtime: i64, model: &str, faces: usize) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO face_scans (path, mtime, model, faces) VALUES (?1, ?2, ?3, ?4)",
        params![path.to_string_lossy(), mtime, model, faces as i64],
    )?;
    Ok(())
}

/// Ein erkanntes Gesicht.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Detected {
    pub bx: FaceBox,
    pub score: f32,
    /// Normierter Merkmalsvektor (leer, wenn keiner berechnet wurde)
    pub embedding: Vec<f32>,
    /// Schärfe des Ausschnitts ([`crop_sharpness`]), falls gemessen
    pub sharpness: Option<f32>,
    /// Merkmalspunkte, normiert wie `bx` (siehe [`Landmarks`])
    pub landmarks: Option<Landmarks>,
    /// Kopfdrehung in Grad ([`estimate_yaw`], aus den Punkten in Pixeln berechnet)
    pub yaw: Option<f32>,
}

/// Überdeckung, ab der eine Erkennung als dasselbe Gesicht gilt wie ein vorhandener Eintrag.
pub const SAME_FACE_IOU: f32 = 0.35;

/// Speichert das Ergebnis eines Scans: Alte automatische, noch offene Gesichter derselben
/// Datei werden ersetzt; Erkennungen, die ein vorhandenes Gesicht (bestätigt, ignoriert,
/// aus XMP) überdecken, ergänzen dort nur den Merkmalsvektor. Eine kurze Transaktion.
pub fn store_scan(lib: &Library, t: &Target, model: &str, found: &[Detected]) -> Result<()> {
    // während eines laufenden Scans ausgeschaltet: nichts mehr eintragen
    if is_excluded(lib, &t.folder)? {
        return Ok(());
    }
    let tx = lib.conn.unchecked_transaction()?;
    let folder = t.folder.to_string_lossy().to_string();
    let path = t.path.to_string_lossy().to_string();
    tx.execute(
        "DELETE FROM faces WHERE path = ?1 AND source = 'auto' AND state IN ('new', 'suggested') AND person_id IS NULL",
        [&path],
    )?;
    let existing: Vec<(i64, FaceBox, bool)> = {
        let mut st = tx.prepare("SELECT id, x, y, w, h, embedding IS NOT NULL AND model = ?3 FROM faces WHERE folder = ?1 AND stem = ?2")?;
        let rows = st.query_map(params![folder, t.stem, model], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                FaceBox { x: r.get::<_, f64>(1)? as f32, y: r.get::<_, f64>(2)? as f32, w: r.get::<_, f64>(3)? as f32, h: r.get::<_, f64>(4)? as f32 },
                r.get::<_, bool>(5)?,
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let mut used: HashSet<i64> = HashSet::new();
    for d in found {
        let blob = (!d.embedding.is_empty()).then(|| emb_to_blob(&d.embedding));
        let lm = d.landmarks.as_ref().map(landmarks_to_blob);
        let hit = existing
            .iter()
            .filter(|(id, _, _)| !used.contains(id))
            .map(|(id, b, has)| (*id, d.bx.iou(b), *has))
            .filter(|(_, iou, _)| *iou >= SAME_FACE_IOU)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        match hit {
            Some((id, _, _)) => {
                used.insert(id);
                // Vektor ergänzen/erneuern; Rahmen und Zuordnung bleiben (z. B. aus Lightroom).
                // Merkmalspunkte nur bei eigenen Erkennungen (der Rahmen stammt von YuNet)
                tx.execute(
                    "UPDATE faces SET embedding = ?2, model = ?3, path = ?4, score = MAX(score, ?5), sharpness = COALESCE(?6, sharpness),
                       landmarks = CASE WHEN source = 'auto' THEN ?7 ELSE landmarks END,
                       yaw = CASE WHEN source = 'auto' THEN ?8 ELSE yaw END
                     WHERE id = ?1",
                    params![id, blob, model, path, d.score as f64, d.sharpness.map(|s| s as f64), lm, d.yaw.map(|v| v as f64)],
                )?;
            }
            None => {
                tx.execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, embedding, model, state, source, sharpness, landmarks, yaw)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'new', 'auto', ?11, ?12, ?13)",
                    params![
                        path,
                        folder,
                        t.stem,
                        d.bx.x as f64,
                        d.bx.y as f64,
                        d.bx.w as f64,
                        d.bx.h as f64,
                        d.score as f64,
                        blob,
                        model,
                        d.sharpness.map(|s| s as f64),
                        lm,
                        d.yaw.map(|v| v as f64)
                    ],
                )?;
            }
        }
    }
    record_scan(&tx, &t.path, t.mtime, model, found.len())?;
    // Merkmalspunkte gleich mit erkannt: kein Nachtragen nötig
    tx.execute("UPDATE face_scans SET landmarks = ?2 WHERE path = ?1", params![path, LANDMARKS_VERSION])?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Merkmalspunkte und Kopfdrehung nachtragen
// ---------------------------------------------------------------------------

/// Stand der Merkmalspunkte in `face_scans.landmarks`: Dateien mit kleinerem Wert (älter
/// als die Spalte: 0) werden einmal im Hintergrund nachbearbeitet. Erhöhen, wenn sich die
/// Schätzung so ändert, dass alle Gesichter neu berechnet werden sollen.
pub const LANDMARKS_VERSION: i64 = 1;

/// Spalten für Merkmalspunkte und Kopfdrehung anlegen (idempotent, alte Datenbanken behalten
/// alle Daten; ohne Schema-Version, damit parallel entstehende Migrationen nicht kollidieren):
/// * `faces.landmarks` BLOB – 10 × f32 ([`landmarks_to_blob`]), normiert wie `x`/`y`
/// * `faces.yaw` REAL – Betrag der Kopfdrehung in Grad (0 = frontal, 90 = Profil, NULL = unbekannt)
/// * `face_scans.landmarks` INTEGER – [`LANDMARKS_VERSION`], mit dem die Datei bearbeitet ist
///
/// Manuell gezogene und aus XMP gelesene Rahmen bekommen keine Werte (NULL).
pub fn ensure_columns(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let has = |table: &str, col: &str| -> rusqlite::Result<bool> {
        Ok(conn.query_row(&format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"), [col], |r| r.get::<_, i64>(0))? > 0)
    };
    for (table, col, ty) in [("faces", "landmarks", "BLOB"), ("faces", "yaw", "REAL"), ("face_scans", "landmarks", "INTEGER NOT NULL DEFAULT 0")] {
        if !has(table, col)? {
            // Zwei Prozesse können gleichzeitig öffnen: „gibt es schon“ ist dann kein Fehler
            if let Err(e) = conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty};"))
                && !has(table, col)?
            {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Dateien, deren Gesichter noch keine Merkmalspunkte haben: mit `model` durchsucht, mit
/// Gesichtern, Stand unter [`LANDMARKS_VERSION`], nicht ausgeblendet. Höchstens `limit`,
/// neueste Ordner zuerst. (Pfad, Ordner, Stamm)
pub fn landmarks_pending(lib: &Library, model: &str, limit: usize) -> Result<Vec<(PathBuf, String, String)>> {
    let sql = format!(
        "SELECT fs.path, f.folder, f.stem FROM face_scans fs JOIN files f ON f.path = fs.path
         WHERE fs.model = ?1 AND fs.faces > 0 AND fs.landmarks < ?2 AND {}
         ORDER BY f.folder DESC, f.stem LIMIT ?3",
        crate::hidden::visible_sql("f")
    );
    let mut st = lib.conn.prepare(&sql)?;
    let rows = st.query_map(params![model, LANDMARKS_VERSION, limit as i64], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Noch nachzutragende bzw. alle Dateien mit Gesichtern (für die Fortschrittsanzeige).
pub fn landmarks_counts(lib: &Library, model: &str) -> Result<(usize, usize)> {
    Ok(lib.conn.query_row(
        "SELECT COALESCE(SUM(landmarks < ?2), 0), COUNT(*) FROM face_scans WHERE model = ?1 AND faces > 0",
        params![model, LANDMARKS_VERSION],
        |r| Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize)),
    )?)
}

/// Rein: ordnet erneut erkannte Gesichter gespeicherten Rahmen zu – größte Überdeckung
/// zuerst, jede Seite höchstens einmal, ab [`SAME_FACE_IOU`]. Liefert (Index gespeichert,
/// Index erkannt).
pub fn match_boxes(stored: &[FaceBox], found: &[FaceBox]) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
    for (i, a) in stored.iter().enumerate() {
        for (j, b) in found.iter().enumerate() {
            let iou = a.iou(b);
            if iou >= SAME_FACE_IOU {
                pairs.push((iou, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let (mut si, mut fj) = (HashSet::new(), HashSet::new());
    let mut out = Vec::new();
    for (_, i, j) in pairs {
        if !si.contains(&i) && !fj.contains(&j) {
            si.insert(i);
            fj.insert(j);
            out.push((i, j));
        }
    }
    out
}

/// Trägt für die automatisch erkannten Gesichter einer Datei Merkmalspunkte und
/// Kopfdrehung aus einer erneuten Erkennung (`found`) nach – **nur** diese beiden Spalten;
/// Rahmen, Personen, Bestätigungen und Merkmalsvektoren bleiben unberührt. Zuordnung über
/// die Überdeckung ([`match_boxes`]); nicht wiedergefundene Gesichter bleiben NULL. Die
/// Datei gilt danach als bearbeitet. Gibt die Zahl ergänzter Gesichter zurück.
pub fn store_landmarks(lib: &Library, path: &Path, found: &[Detected]) -> Result<usize> {
    let tx = lib.conn.unchecked_transaction()?;
    let p = path.to_string_lossy().to_string();
    let stored: Vec<(i64, FaceBox)> = {
        let mut st = tx.prepare("SELECT id, x, y, w, h FROM faces WHERE path = ?1 AND source = 'auto'")?;
        let rows = st.query_map([&p], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                FaceBox { x: r.get::<_, f64>(1)? as f32, y: r.get::<_, f64>(2)? as f32, w: r.get::<_, f64>(3)? as f32, h: r.get::<_, f64>(4)? as f32 },
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let boxes: Vec<FaceBox> = stored.iter().map(|s| s.1).collect();
    let fb: Vec<FaceBox> = found.iter().map(|d| d.bx).collect();
    let mut n = 0;
    {
        let mut up = tx.prepare("UPDATE faces SET landmarks = ?2, yaw = ?3 WHERE id = ?1 AND source = 'auto'")?;
        for (i, j) in match_boxes(&boxes, &fb) {
            let d = &found[j];
            if d.landmarks.is_none() && d.yaw.is_none() {
                continue;
            }
            n += up.execute(params![stored[i].0, d.landmarks.as_ref().map(landmarks_to_blob), d.yaw.map(|v| v as f64)])?;
        }
    }
    tx.execute("UPDATE face_scans SET landmarks = ?2 WHERE path = ?1", params![p, LANDMARKS_VERSION])?;
    tx.commit()?;
    Ok(n)
}

/// Markiert eine Datei als bearbeitet, ohne etwas einzutragen (Datei nicht lesbar).
pub fn skip_landmarks(lib: &Library, path: &Path) -> Result<()> {
    lib.conn.execute("UPDATE face_scans SET landmarks = ?2 WHERE path = ?1", params![path.to_string_lossy(), LANDMARKS_VERSION])?;
    Ok(())
}

/// Speicherort des Gesichtsausschnitts (Vorschau-Cache, jederzeit neu erzeugbar).
pub fn crop_path(path: &Path, bx: &FaceBox) -> PathBuf {
    if crate::preview::is_private(path) { private_crop_path(path, bx) } else { central_crop_path(path, bx) }
}

fn crop_key(path: &Path, bx: &FaceBox) -> String {
    let key = format!("{}|{:.4}|{:.4}|{:.4}|{:.4}", path.to_string_lossy().to_lowercase(), bx.x, bx.y, bx.w, bx.h);
    blake3::hash(key.as_bytes()).to_hex()[..32].to_string()
}

/// Ort im gemeinsamen Cache (`…\previews\faces`).
pub fn central_crop_path(path: &Path, bx: &FaceBox) -> PathBuf {
    let h = crop_key(path, bx);
    crate::paths::preview_dir().join("faces").join(&h[..2]).join(format!("{h}.jpg"))
}

/// Ort für ausgeblendete Aufnahmen: `<Ordner>\.fotosync\faces` (siehe [`crate::preview`]).
pub fn private_crop_path(path: &Path, bx: &FaceBox) -> PathBuf {
    // Schlüssel aus Dateiname + Rahmen (Ordner umbenennen/verschieben macht ihn nicht ungültig)
    let name = Path::new(path.file_name().unwrap_or_default());
    crate::preview::private_dir(path, "faces").join(format!("{}.jpg", crop_key(name, bx)))
}

/// Ausschnitt um ein Gesicht (quadratisch, mit Rand) aus einem gedrehten Bild.
pub fn crop_face(img: &image::DynamicImage, bx: &FaceBox, size: u32) -> image::DynamicImage {
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    let (cx, cy) = bx.center();
    let side = (bx.w * iw).max(bx.h * ih) * 1.5;
    let side = side.max(8.0).min(iw.min(ih));
    let x0 = (cx * iw - side / 2.0).clamp(0.0, iw - side);
    let y0 = (cy * ih - side / 2.0).clamp(0.0, ih - side);
    let c = img.crop_imm(x0 as u32, y0 as u32, side as u32, side as u32);
    c.resize_exact(size, size, image::imageops::FilterType::Triangle)
}

/// Schärfe eines Gesichtsausschnitts (wie von [`crop_face`] erzeugt, 160 px): Standardabweichung
/// des Laplace-Filters im mittleren Bereich, wo das Gesicht liegt. Weil kleine Gesichter dafür
/// hochskaliert werden, fließt die Größe mit ein: Ein kleines Gesicht im Hintergrund ist
/// hier genauso „weich“ wie ein unscharfes.
pub fn crop_sharpness(crop: &image::GrayImage) -> f32 {
    let (w, h) = crop.dimensions();
    if w < 9 || h < 9 {
        return 0.0;
    }
    // Gesicht = mittlere 2/3 des Ausschnitts (Rand 1.5×)
    let (x0, x1, y0, y1) = (w / 6 + 1, w - w / 6 - 1, h / 6 + 1, h - h / 6 - 1);
    let (mut sum, mut sq, mut n) = (0f64, 0f64, 0f64);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = |dx: i32, dy: i32| crop.get_pixel((x as i32 + dx) as u32, (y as i32 + dy) as u32).0[0] as f64;
            let l = p(-1, 0) + p(1, 0) + p(0, -1) + p(0, 1) - 4.0 * p(0, 0);
            sum += l;
            sq += l * l;
            n += 1.0;
        }
    }
    let mean = sum / n;
    ((sq / n - mean * mean).max(0.0)).sqrt() as f32
}

/// Schärfe, unter der ein Gesicht als „ganz unscharf“ gilt ([`crop_sharpness`]).
pub const BLURRY_SHARPNESS: f32 = 3.0;
/// … aber nur, wenn es höchstens so breit ist (Anteil an der Bildbreite): große
/// Gesichter sind selten Leute im Hintergrund, und ihr Ausschnitt ist eher zu weich
/// (Porträt, Gegenlicht) als unbrauchbar.
pub const BLURRY_MAX_WIDTH: f32 = 0.06;

/// Bekommt dieses Gesicht keine Personen-Vorschläge? `None` = noch nicht gemessen; ein
/// negativer Wert = nicht messbar (kein Ausschnitt) – beides zählt als scharf.
pub fn is_blurry(sharpness: Option<f32>, width: f32) -> bool {
    sharpness.is_some_and(|s| (0.0..BLURRY_SHARPNESS).contains(&s)) && width <= BLURRY_MAX_WIDTH
}

/// Misst die Schärfe noch nicht gemessener offener Gesichter anhand der Ausschnitte im
/// Vorschau-Cache (höchstens `limit` Stück, eine Transaktion). Gibt die Anzahl zurück;
/// 0 = alles gemessen. Fehlt ein Ausschnitt, wird -1 gespeichert (nicht erneut versuchen).
pub fn backfill_sharpness(lib: &Library, limit: usize) -> Result<usize> {
    let todo: Vec<(i64, String, FaceBox)> = {
        let mut st = lib.conn.prepare(
            "SELECT id, path, x, y, w, h FROM faces
             WHERE sharpness IS NULL AND embedding IS NOT NULL AND person_id IS NULL AND state IN ('new', 'suggested')
             LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                FaceBox { x: r.get::<_, f64>(2)? as f32, y: r.get::<_, f64>(3)? as f32, w: r.get::<_, f64>(4)? as f32, h: r.get::<_, f64>(5)? as f32 },
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    // Messen ohne offene Transaktion (Dateien lesen dauert)
    let measured: Vec<(i64, f32)> = todo
        .iter()
        .map(|(id, path, bx)| {
            let s = image::open(crop_path(Path::new(path), bx)).map(|img| crop_sharpness(&img.to_luma8())).unwrap_or(-1.0);
            (*id, s)
        })
        .collect();
    let tx = lib.conn.unchecked_transaction()?;
    {
        let mut up = tx.prepare("UPDATE faces SET sharpness = ?2 WHERE id = ?1 AND sharpness IS NULL")?;
        for (id, s) in &measured {
            up.execute(params![id, *s as f64])?;
        }
    }
    tx.commit()?;
    Ok(measured.len())
}

/// Erzeugt einen Gesichtsausschnitt und legt ihn im Cache ab (Ort siehe [`crop_path`]).
/// Liefert Ausschnitt und Schärfe ([`crop_sharpness`]).
pub fn write_crop(img: &image::DynamicImage, path: &Path, bx: &FaceBox) -> Result<(image::DynamicImage, f32)> {
    let c = crop_face(img, bx, 160);
    let sharp = crop_sharpness(&c.to_luma8());
    let out = crop_path(path, bx);
    crate::preview::create_cache_dir(&out)?;
    let tmp = out.with_extension("tmp");
    {
        let f = std::fs::File::create(&tmp)?;
        let mut w = std::io::BufWriter::new(f);
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 85);
        c.to_rgb8().write_with_encoder(enc)?;
    }
    std::fs::rename(&tmp, &out)?;
    Ok((c, sharp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Meta;

    fn unit(v: &[f32]) -> Vec<f32> {
        let mut v = v.to_vec();
        normalize(&mut v);
        v
    }

    #[test]
    fn blob_roundtrip_and_cosine() {
        let v = vec![0.5f32, -1.25, 3.0];
        assert_eq!(blob_to_emb(&emb_to_blob(&v)), v);
        assert!((cosine(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        let a = FaceBox { x: 0.0, y: 0.0, w: 0.5, h: 0.5 };
        let b = FaceBox { x: 0.25, y: 0.0, w: 0.5, h: 0.5 };
        assert!((a.iou(&b) - 1.0 / 3.0).abs() < 1e-5);
        assert_eq!(a.iou(&FaceBox { x: 0.6, y: 0.6, w: 0.1, h: 0.1 }), 0.0);
    }

    #[test]
    fn snapshot_restores_assign_merge_and_delete() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let erika = get_or_create_person(&lib, "Erika").unwrap();
        let otto = get_or_create_person(&lib, "Otto").unwrap();
        set_person_keywords(&lib, otto, &["Familie".into()]).unwrap();
        let mut ids = Vec::new();
        for stem in ["a", "b", "c"] {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state) VALUES (?1, 'C:\\Fotos', ?2, 0.1, 0.1, 0.2, 0.2, 0.9, 'new')",
                    params![format!("C:\\Fotos\\{stem}.jpg"), stem],
                )
                .unwrap();
            ids.push(lib.conn.last_insert_rowid());
        }
        assign(&lib, &ids[..1], otto).unwrap();
        reject_suggestions(&lib, &ids[2..]).unwrap();
        lib.conn.execute("INSERT INTO face_rejections (face_id, person_id) VALUES (?1, ?2)", params![ids[1], otto]).unwrap();
        let state = |lib: &Library| {
            let f: Vec<(Option<i64>, String)> = ids.iter().map(|id| lib.conn.query_row("SELECT person_id, state FROM faces WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()).collect();
            let p: Vec<(i64, String, String)> = {
                let mut st = lib.conn.prepare("SELECT id, name, keywords FROM persons ORDER BY id").unwrap();
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
            };
            let mut st = lib.conn.prepare("SELECT face_id, person_id FROM face_rejections ORDER BY 1, 2").unwrap();
            let r: Vec<(i64, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
            (f, p, r)
        };
        let start = state(&lib);

        // Zuordnen zu einer neuen Person
        let snap0 = snapshot(&lib, &ids[1..2], &[]).unwrap();
        let hanna = get_or_create_person(&lib, "Hanna").unwrap();
        assign(&lib, &ids[1..2], hanna).unwrap();
        let mut snap0 = snap0;
        snap0.created.push(hanna);
        let (groups, _) = restore(&lib, &snap0).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(state(&lib), start, "Zuordnen rückgängig, neue Person wieder weg");

        // Zusammenführen
        let snap = snapshot(&lib, &[], &[otto, erika]).unwrap();
        merge_persons(&lib, otto, erika).unwrap();
        assert_ne!(state(&lib), start);
        let (_, remove) = restore(&lib, &snap).unwrap();
        assert!(remove.iter().any(|k| k == "Familie"));
        assert_eq!(state(&lib), start, "Zusammenführen rückgängig");

        // Löschen
        let snap = snapshot(&lib, &[], &[otto]).unwrap();
        delete_person(&lib, otto).unwrap();
        restore(&lib, &snap).unwrap();
        assert_eq!(state(&lib), start, "Löschen rückgängig");

        // Als JSON speicherbar
        let json = serde_json::to_string(&snap).unwrap();
        assert_eq!(serde_json::from_str::<Snapshot>(&json).unwrap(), snap);
    }

    #[test]
    fn person_faces_sorted_by_date() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let pid = get_or_create_person(&lib, "Testperson").unwrap();
        // (Ordner, Name, Aufnahmedatum): Ordnerreihenfolge passt absichtlich nicht zum Datum
        let shots = [("C:\\b", "x", Some("2019-05-01T10:00:00")), ("C:\\a", "y", Some("2021-01-01T08:00:00")), ("C:\\c", "z", None)];
        for (folder, stem, taken) in shots {
            let path = format!("{folder}\\{stem}.jpg");
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken) VALUES (?1, ?2, ?3, 'JPG', 'jpeg', 1, 0, ?4)",
                    params![path, folder, stem, taken],
                )
                .unwrap();
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state, person_id) VALUES (?1, ?2, ?3, 0.1, 0.1, 0.2, 0.2, 0.9, 'confirmed', ?4)",
                    params![path, folder, stem, pid],
                )
                .unwrap();
        }
        // Gesicht in einer Aufnahme ohne Dateieintrag: kein Datum, steht am Ende
        lib.conn
            .execute(
                "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state, person_id) VALUES ('C:\\d\\w.jpg', 'C:\\d', 'w', 0.1, 0.1, 0.2, 0.2, 0.9, 'confirmed', ?1)",
                [pid],
            )
            .unwrap();
        let stems = |o: PersonOrder| faces_of_person(&lib, pid, o).unwrap().into_iter().map(|(f, _)| f.stem).collect::<Vec<_>>();
        // „z“ hat kein EXIF-Datum: Änderungsdatum 1970 zählt
        assert_eq!(stems(PersonOrder::Newest), ["y", "x", "z", "w"]);
        assert_eq!(stems(PersonOrder::Oldest), ["z", "x", "y", "w"]);
        assert_eq!(stems(PersonOrder::Folder), ["w", "z", "x", "y"]);
        let dated = faces_of_person(&lib, pid, PersonOrder::Newest).unwrap();
        assert_eq!(dated[0].1.as_deref(), Some("2021-01-01T08:00:00"));
        assert_eq!(dated[3].1, None);
    }

    #[test]
    fn best_photo_per_month() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let pid = get_or_create_person(&lib, "Testperson").unwrap();
        crate::quality::ensure_table(&lib.conn).unwrap();
        crate::quality_ai::ensure_table(&lib.conn).unwrap();
        // (Name, Datum, Gesichtsbreite, Sterne, Pick, KI-Wert)
        let shots = [
            ("a", "2019-05-01T10:00:00", 0.10, 0, 0, Some(40.0)),
            ("b", "2019-05-20T10:00:00", 0.10, 0, 0, Some(90.0)), // beste Qualität im Mai
            ("c", "2019-05-21T10:00:00", 0.30, 5, 1, Some(99.0)), // abgelehnt: zählt nicht
            ("d", "2019-07-02T10:00:00", 0.05, 3, 0, None),       // Sterne schlagen …
            ("e", "2019-07-03T10:00:00", 0.30, 0, 0, Some(95.0)), // … gute Qualität
            ("f", "2020-01-02T10:00:00", 0.20, 0, 0, None),
        ];
        for (stem, taken, w, rating, pick, ai) in shots {
            let (folder, path) = ("C:\\p".to_string(), format!("C:\\p\\{stem}.jpg"));
            lib.conn
                .execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken) VALUES (?1, ?2, ?3, 'JPG', 'jpeg', 1, 0, ?4)", params![path, folder, stem, taken])
                .unwrap();
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state, person_id) VALUES (?1, ?2, ?3, 0.1, 0.1, ?4, ?4, 0.9, 'confirmed', ?5)",
                    params![path, folder, stem, w, pid],
                )
                .unwrap();
            lib.conn.execute("INSERT INTO labels (folder, stem, rating, pick) VALUES (?1, ?2, ?3, ?4)", params![folder, stem, rating, pick]).unwrap();
            if let Some(s) = ai {
                lib.conn.execute("INSERT INTO quality_ai (folder, stem, score) VALUES (?1, ?2, ?3)", params![folder, stem, s]).unwrap();
            }
        }
        let best = best_per_month(&lib, pid).unwrap();
        let got: Vec<(&str, &str, usize)> = best.iter().map(|b| (b.month.as_str(), b.face.stem.as_str(), b.photos)).collect();
        assert_eq!(got, [("2019-05", "b", 3), ("2019-07", "d", 2), ("2020-01", "f", 1)]);
        assert_eq!(best[0].taken, "2019-05-20T10:00:00");
    }

    #[test]
    fn accept_hides_small_faces_reversibly() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        assert_eq!(accept(&lib), Accept::default());
        let ins = |w: f64, score: f64| {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state) VALUES ('C:\\a\\x.jpg', 'C:\\a', 'x', 0.1, 0.1, ?1, ?1, ?2, 'new')",
                    params![w, score],
                )
                .unwrap()
        };
        ins(0.20, 0.95);
        ins(0.02, 0.95);
        ins(0.10, 0.72);
        assert_eq!(unknown_faces(&lib).unwrap().len(), 3);
        let a = Accept { min_size: 0.03, min_score: 0.8 };
        assert_eq!(count_not_accepted(&lib, &a).unwrap(), 2);
        let hidden = not_accepted_faces(&lib, &a, 10).unwrap();
        assert_eq!(hidden.len(), 2);
        assert!(hidden[0].bx.w > hidden[1].bx.w, "größte zuerst");
        assert_eq!(unnamed_per_group(&lib).unwrap().get(&("c:\\a".to_string(), "x".to_string())), Some(&3));
        set_accept(&lib, a).unwrap();
        assert_eq!(accept(&lib), Accept { min_size: 0.03, min_score: 0.8 });
        assert_eq!(unknown_faces(&lib).unwrap().len(), 1);
        assert_eq!(unnamed_per_group(&lib).unwrap().get(&("c:\\a".to_string(), "x".to_string())), Some(&1));
        assert!(a.accepts(&FaceBox { x: 0.0, y: 0.0, w: 0.01, h: 0.05 }, 0.9));
        assert!(!a.accepts(&FaceBox { x: 0.0, y: 0.0, w: 0.02, h: 0.02 }, 0.9));
        // von Hand freigegeben: zählt trotz Grenze
        assert_eq!(keep_faces(&lib, &[hidden[1].id]).unwrap(), 1);
        assert_eq!(unknown_faces(&lib).unwrap().len(), 2);
        assert_eq!(count_not_accepted(&lib, &a).unwrap(), 1);
        // zurück auf keine Grenze: alle wieder da
        set_accept(&lib, Accept::default()).unwrap();
        assert_eq!(unknown_faces(&lib).unwrap().len(), 3);
    }

    #[test]
    fn photo_assignment_one_person_once() {
        let p = SuggestParams::default();
        // Gesicht 0 passt besser zu Anna (1) als Gesicht 1; Gesicht 1 passt danach zu Ben (2),
        // bekommt ihn aber nicht als Ersatz
        let f0: Vec<Ranked> = vec![(1, 0.80, 0.80), (2, 0.30, 0.30)];
        let f1: Vec<Ranked> = vec![(1, 0.70, 0.70), (2, 0.60, 0.60), (3, 0.20, 0.20)];
        let none = HashSet::new();
        assert_eq!(assign_photo(&[f0.clone(), f1.clone()], &none, &p), vec![Some((1, 0.80)), None]);
        // Reihenfolge der Gesichter spielt keine Rolle
        assert_eq!(assign_photo(&[f1.clone(), f0.clone()], &none, &p), vec![None, Some((1, 0.80))]);
        // verschiedene beste Personen: beide Vorschläge
        let f3: Vec<Ranked> = vec![(2, 0.65, 0.65), (1, 0.40, 0.40)];
        assert_eq!(assign_photo(&[f0.clone(), f3], &none, &p), vec![Some((1, 0.80)), Some((2, 0.65))]);
        // ohne zweite passende Person: nur der bessere Vorschlag
        let f2: Vec<Ranked> = vec![(1, 0.70, 0.70), (3, 0.20, 0.20)];
        assert_eq!(assign_photo(&[f0.clone(), f2.clone()], &none, &p), vec![Some((1, 0.80)), None]);
        // Anna ist auf dem Bild schon bestätigt: keinem Gesicht mehr vorschlagen
        let anna: HashSet<i64> = [1].into();
        assert_eq!(assign_photo(&[f0.clone(), f2], &anna, &p), vec![None, None]);
        // Gesicht 0 hat Anna abgelehnt (fehlt in der Rangliste): Gesicht 1 bekommt sie
        let f0_rej: Vec<Ranked> = vec![(2, 0.30, 0.30)];
        assert_eq!(assign_photo(&[f0_rej, f1], &none, &p), vec![None, Some((1, 0.70))]);
    }

    #[test]
    fn series_lifts_score_but_keeps_margin_rule() {
        let erika = PersonExamples { person: 1, embs: vec![unit(&[1.0, 0.0, 0.0])] };
        let ben = PersonExamples { person: 2, embs: vec![unit(&[0.0, 1.0, 0.0])] };
        let persons = [erika, ben];
        let p = SuggestParams::default();
        // Bild allein zu schwach (≈ 0,32) …
        let q = unit(&[0.32, 0.0, 0.95]);
        assert_eq!(best_person(&q, &persons, |_| false, &p), None);
        // … aber sehr ähnlich zu Erikas Gesicht in derselben Serie
        let (id, s) = best_person_series(&q, &persons, |_| false, &p, |pid| if pid == 1 { 0.8 } else { 0.0 }).unwrap();
        assert_eq!((id, s), (1, 0.8));
        // Serie einer anderen Person als der besten ändert nichts
        assert_eq!(best_person_series(&q, &persons, |_| false, &p, |pid| if pid == 2 { 0.9 } else { 0.0 }), None);
        assert_eq!(parse_taken("2024-09-26T01:04:11"), Some(1_727_312_651));
    }

    #[test]
    fn scan_status_sums_subfolders() {
        let mut d = HashMap::new();
        d.insert(r"d:\fotos\2026\01".to_string(), (10, 10));
        d.insert(r"d:\fotos\2026\02".to_string(), (5, 0));
        d.insert(r"d:\fotos".to_string(), (1, 1));
        let r = scan_status_recursive(&d);
        assert_eq!(r[r"d:\fotos\2026\01"], (10, 10));
        assert_eq!(r[r"d:\fotos\2026"], (15, 10));
        assert_eq!(r[r"d:\fotos"], (16, 11));
        assert_eq!(r["d:"], (16, 11));
    }

    #[test]
    fn blurry_needs_low_sharpness_and_small_face() {
        // Detailreiches Muster ist scharf, glatter Verlauf unscharf
        let sharp = image::GrayImage::from_fn(160, 160, |x, y| image::Luma([if (x / 3 + y / 3) % 2 == 0 { 40 } else { 200 }]));
        let soft = image::GrayImage::from_fn(160, 160, |x, _| image::Luma([(x as f32 * 1.2) as u8]));
        assert!(crop_sharpness(&sharp) > 20.0);
        assert!(crop_sharpness(&soft) < 1.0);
        assert!(is_blurry(Some(1.0), 0.03));
        assert!(!is_blurry(Some(1.0), 0.2), "große Gesichter bleiben");
        assert!(!is_blurry(Some(8.0), 0.03));
        assert!(!is_blurry(None, 0.03), "noch nicht gemessen");
        assert!(!is_blurry(Some(-1.0), 0.03), "nicht messbar");
    }

    #[test]
    fn best_person_respects_threshold_margin_and_rejections() {
        let erika = PersonExamples { person: 1, embs: vec![unit(&[1.0, 0.1, 0.0]), unit(&[1.0, -0.1, 0.0]), unit(&[0.9, 0.0, 0.1])] };
        let ben = PersonExamples { person: 2, embs: vec![unit(&[0.0, 1.0, 0.0]), unit(&[0.1, 1.0, 0.0])] };
        let persons = [erika, ben];
        let p = SuggestParams::default();
        let q = unit(&[1.0, 0.05, 0.0]);
        let (id, s) = best_person(&q, &persons, |_| false, &p).unwrap();
        assert_eq!(id, 1);
        assert!(s > 0.9);
        // abgelehnt → zweitbeste Person nur, wenn ähnlich genug
        assert_eq!(best_person(&q, &persons, |pid| pid == 1, &p), None);
        // weit weg von allen
        assert_eq!(best_person(&unit(&[0.0, 0.0, 1.0]), &persons, |_| false, &p), None);
        // zwei Personen gleich ähnlich → kein eindeutiger Vorschlag
        let mid = unit(&[1.0, 1.0, 0.0]);
        let twins = [PersonExamples { person: 1, embs: vec![unit(&[1.0, 0.9, 0.0])] }, PersonExamples { person: 2, embs: vec![unit(&[0.9, 1.0, 0.0])] }];
        assert_eq!(best_person(&mid, &twins, |_| false, &p), None);
        assert_eq!(thin((0..10).collect::<Vec<_>>(), 5), vec![0, 2, 4, 6, 8]);
    }

    #[test]
    fn clusters_similar_faces() {
        let embs = vec![
            unit(&[1.0, 0.0, 0.0]),
            unit(&[0.0, 1.0, 0.0]),
            unit(&[0.95, 0.1, 0.0]),
            unit(&[0.0, 0.0, 1.0]),
            unit(&[0.1, 0.97, 0.0]),
            unit(&[0.98, 0.0, 0.1]),
        ];
        let c = cluster(&embs, 0.8);
        assert_eq!(c, vec![vec![0, 2, 5], vec![1, 4], vec![3]]);
        assert!(cluster(&[], 0.5).is_empty());
    }

    #[test]
    fn similar_faces_stand_together_and_persons_ranked() {
        let embs = vec![
            unit(&[1.0, 0.0, 0.0]),
            unit(&[0.0, 1.0, 0.0]),
            unit(&[0.95, 0.1, 0.0]),
            unit(&[0.0, 0.0, 1.0]),
            unit(&[0.1, 0.97, 0.0]),
            unit(&[0.98, 0.0, 0.1]),
        ];
        let o = similarity_order(&embs);
        assert_eq!(o.len(), 6);
        let pos = |i: usize| o.iter().position(|&x| x == i).unwrap();
        // die drei „x“-Gesichter und die zwei „y“-Gesichter stehen jeweils beieinander
        let mut xs = [pos(0), pos(2), pos(5)];
        xs.sort();
        assert_eq!(xs[2] - xs[0], 2);
        assert_eq!(pos(1).abs_diff(pos(4)), 1);
        assert!(similarity_order(&[]).is_empty());

        let persons = vec![
            PersonExamples { person: 1, embs: vec![unit(&[1.0, 0.0, 0.0])] },
            PersonExamples { person: 2, embs: vec![unit(&[0.0, 1.0, 0.0])] },
            PersonExamples { person: 3, embs: vec![] },
        ];
        let r = rank_persons(&[unit(&[0.1, 0.9, 0.0]), unit(&[0.0, 1.0, 0.1])], &persons, 3);
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), vec![2, 1]);
        assert!(rank_persons(&[], &persons, 3).is_empty());
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore-faces-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Merkmalspunkte eines einfachen Kopfmodells (Augen, Nasenspitze vorn, Mundwinkel),
    /// um `yaw` Grad gedreht, um `roll` Grad geneigt, verschoben und skaliert.
    fn head(yaw: f32, roll: f32) -> Landmarks {
        let pts = [(-31.0, 0.0, 0.0), (31.0, 0.0, 0.0), (0.0, 35.0, 30.0), (-25.0, 70.0, -5.0), (25.0, 70.0, -5.0)];
        let (sy, cy) = yaw.to_radians().sin_cos();
        let (sr, cr) = roll.to_radians().sin_cos();
        pts.map(|(x, y, z): (f32, f32, f32)| {
            let xp = x * cy + z * sy;
            (500.0 + 2.0 * (xp * cr - y * sr), 300.0 + 2.0 * (xp * sr + y * cr))
        })
    }

    #[test]
    fn yaw_from_landmarks() {
        let y = |yaw: f32, roll: f32| estimate_yaw(&head(yaw, roll)).unwrap();
        assert!(y(0.0, 0.0) < 1.0, "frontal {}", y(0.0, 0.0));
        assert!((y(20.0, 0.0) - 20.0).abs() < 8.0, "leicht {}", y(20.0, 0.0));
        assert!((y(45.0, 0.0) - 45.0).abs() < 10.0, "halb {}", y(45.0, 0.0));
        assert!(y(75.0, 0.0) > 70.0, "Profil {}", y(75.0, 0.0));
        // Richtung egal (Betrag), Neigung des Kopfes ändert nichts, Größe/Lage auch nicht
        assert!((y(-30.0, 0.0) - y(30.0, 0.0)).abs() < 0.01);
        assert!((y(30.0, 25.0) - y(30.0, 0.0)).abs() < 0.01);
        assert!((y(30.0, -40.0) - y(30.0, 0.0)).abs() < 0.01);
        assert!(nose_offset(&head(30.0, 0.0)).unwrap() > 0.0 && nose_offset(&head(-30.0, 0.0)).unwrap() < 0.0);
        // stetig steigend
        let v: Vec<f32> = (0..9).map(|i| y(i as f32 * 10.0, 0.0)).collect();
        assert!(v.windows(2).all(|w| w[1] > w[0]), "{v:?}");
        // Profil, bei dem Augen und Mundwinkel zusammenfallen: trotzdem ein (hoher) Wert
        let mut p = head(0.0, 0.0);
        p[0] = p[1];
        p[3] = p[4];
        p[2].0 += 40.0;
        assert!(estimate_yaw(&p).unwrap() > 85.0);
        // unbrauchbar
        assert_eq!(estimate_yaw(&[(1.0, 1.0); 5]), None);
        assert_eq!(estimate_yaw(&[(f32::NAN, 1.0), (2.0, 1.0), (1.5, 2.0), (1.0, 3.0), (2.0, 3.0)]), None);
        // BLOB hin und zurück
        let h = head(10.0, 5.0);
        assert_eq!(blob_to_landmarks(&landmarks_to_blob(&h)), Some(h));
        assert_eq!(blob_to_landmarks(&[0u8; 12]), None);
    }

    #[test]
    fn landmark_columns_added_without_data_loss() {
        let d = tmp("lmcols");
        let db = d.join("lib.sqlite");
        {
            let lib = Library::open(&db).unwrap();
            lib.conn
                .execute("INSERT INTO faces (path, folder, stem, x, y, w, h, embedding, person_id, state) VALUES ('p', 'D:\\F', 'A', 0.1, 0.2, 0.3, 0.4, x'01', NULL, 'new')", [])
                .unwrap();
            lib.conn.execute("INSERT INTO face_scans (path, mtime, model, faces) VALUES ('p', 1, 'm', 1)", []).unwrap();
            // Stand vor dieser Funktion nachstellen
            lib.conn.execute_batch("ALTER TABLE faces DROP COLUMN yaw; ALTER TABLE faces DROP COLUMN landmarks; ALTER TABLE face_scans DROP COLUMN landmarks;").unwrap();
        }
        let lib = Library::open(&db).unwrap();
        ensure_columns(&lib.conn).unwrap(); // zweimal: nichts passiert
        let row: (f64, Option<f64>, Option<Vec<u8>>, Vec<u8>, i64) = lib
            .conn
            .query_row("SELECT f.h, f.yaw, f.landmarks, f.embedding, s.landmarks FROM faces f JOIN face_scans s ON s.path = f.path", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!(row, (0.4, None, None, vec![1u8], 0));
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backfill_landmarks_keeps_person_data() {
        let d = tmp("lmfill");
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let path = d.join("A.JPG");
        let p = path.to_string_lossy().to_string();
        let folder = d.to_string_lossy().to_string();
        lib.conn
            .execute("INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, 'A', 'JPG', 'jpeg', 1, 5)", params![p, folder])
            .unwrap();
        let erika = get_or_create_person(&lib, "Erika").unwrap();
        let ins = |x: f64, source: &str, state: &str, person: Option<i64>| {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, embedding, model, person_id, state, suggested_id, suggested_score, source, sharpness)
                     VALUES (?1, ?2, 'A', ?3, 0.2, 0.2, 0.3, 0.9, x'0102', 'm', ?4, ?5, ?4, 0.7, ?6, 12.5)",
                    params![p, folder, x, person, state, source],
                )
                .unwrap();
            lib.conn.last_insert_rowid()
        };
        let confirmed = ins(0.1, SOURCE_AUTO, STATE_CONFIRMED, Some(erika));
        let open = ins(0.5, SOURCE_AUTO, STATE_NEW, None);
        let manual = ins(0.75, SOURCE_MANUAL, STATE_CONFIRMED, Some(erika));
        let lost = ins(0.4, SOURCE_AUTO, STATE_IGNORED, None);
        lib.conn.execute("DELETE FROM faces WHERE id = ?1", [lost]).unwrap(); // (nur id-Lücke)
        let lost = lib
            .conn
            .execute("INSERT INTO faces (path, folder, stem, x, y, w, h, source, state) VALUES (?1, ?2, 'A', 0.1, 0.7, 0.05, 0.05, 'auto', 'new')", params![p, folder])
            .map(|_| lib.conn.last_insert_rowid())
            .unwrap();
        record_scan(&lib.conn, &path, 5, "m", 4).unwrap();
        let snapshot = |lib: &Library| -> Vec<String> {
            let mut st = lib
                .conn
                .prepare("SELECT id, path, x, y, w, h, score, hex(embedding), model, person_id, state, suggested_id, suggested_score, source, sharpness FROM faces ORDER BY id")
                .unwrap();
            st.query_map([], |r| Ok(format!("{:?}", (0..15).map(|i| r.get::<_, rusqlite::types::Value>(i).unwrap()).collect::<Vec<_>>())))
                .unwrap()
                .map(|r| r.unwrap())
                .collect()
        };
        let before = snapshot(&lib);
        assert_eq!(landmarks_pending(&lib, "m", 10).unwrap().len(), 1);
        assert_eq!(landmarks_counts(&lib, "m").unwrap(), (1, 1));
        assert!(landmarks_pending(&lib, "anderes", 10).unwrap().is_empty());

        // erneute Erkennung: leicht verschobene Rahmen, eine Fehlerkennung, manuelles Gesicht auch „gefunden“
        let det = |x: f32, yaw: f32| Detected {
            bx: FaceBox { x, y: 0.21, w: 0.2, h: 0.3 },
            score: 0.8,
            landmarks: Some([(x, 0.3), (x + 0.1, 0.3), (x + 0.05, 0.35), (x + 0.02, 0.4), (x + 0.08, 0.4)]),
            yaw: Some(yaw),
            ..Default::default()
        };
        let found = [det(0.52, 40.0), det(0.11, 10.0), det(0.76, 70.0), det(0.3, 55.0)];
        assert_eq!(match_boxes(&[FaceBox { x: 0.1, y: 0.2, w: 0.2, h: 0.3 }], &[found[3].bx, found[1].bx]), vec![(0, 1)]);
        assert_eq!(store_landmarks(&lib, &path, &found).unwrap(), 2);
        assert_eq!(snapshot(&lib), before, "nur landmarks/yaw dürfen sich ändern");
        let yaw = |id: i64| lib.conn.query_row("SELECT yaw FROM faces WHERE id = ?1", [id], |r| r.get::<_, Option<f64>>(0)).unwrap();
        assert_eq!((yaw(confirmed), yaw(open), yaw(manual), yaw(lost)), (Some(10.0), Some(40.0), None, None));
        assert!(face(&lib, confirmed).unwrap().unwrap().yaw == Some(10.0));
        let lm: Vec<u8> = lib.conn.query_row("SELECT landmarks FROM faces WHERE id = ?1", [open], |r| r.get(0)).unwrap();
        assert_eq!(blob_to_landmarks(&lm), found[0].landmarks);
        // erledigt: kein zweiter Durchlauf
        assert!(landmarks_pending(&lib, "m", 10).unwrap().is_empty());
        assert_eq!(landmarks_counts(&lib, "m").unwrap(), (0, 1));

        // neuer Scan speichert die Punkte gleich mit und gilt als erledigt
        let t = Target { path: path.clone(), folder: d.clone(), stem: "A".into(), mtime: 6, exts: vec!["JPG".into()] };
        store_scan(&lib, &t, "m", &[Detected { embedding: vec![1.0, 0.0], ..det(0.52, 33.0) }]).unwrap();
        assert!(face(&lib, open).unwrap().is_none(), "offenes automatisches Gesicht wird ersetzt");
        assert_eq!(yaw(confirmed), Some(10.0), "bestätigtes bleibt");
        let new_yaw: Option<f64> = lib.conn.query_row("SELECT yaw FROM faces WHERE source = 'auto' AND state = 'new' AND x > 0.5", [], |r| r.get(0)).unwrap();
        assert_eq!(new_yaw, Some(33.0));
        assert!(landmarks_pending(&lib, "m", 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_skip_targets_and_store() {
        let d = tmp("scan");
        let a = d.join("2026").join("A");
        let b = d.join("2026").join("A_b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for f in ["X.RAF", "X.JPG", "Y.RAF", "Z.HIF"] {
            std::fs::write(a.join(f), b"x").unwrap();
        }
        std::fs::write(b.join("W.JPG"), b"x").unwrap();
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        for f in ["X.RAF", "X.JPG", "Y.RAF", "Z.HIF"] {
            lib.upsert_file(&a.join(f), &Meta::default(), "", None).unwrap();
        }
        lib.upsert_file(&b.join("W.JPG"), &Meta::default(), "", None).unwrap();

        let all = scan_targets(&lib, &Scope::All).unwrap();
        assert_eq!(all.len(), 3, "{all:?}"); // X (JPG), Y (RAF), W; Z nur HIF
        let x = all.iter().find(|t| t.stem == "X").unwrap();
        assert_eq!(x.path, a.join("X.JPG"));
        assert_eq!(x.exts.len(), 2);
        // nur dieser Ordner: Nachbarordner mit gleichem Anfang gehört nicht dazu
        let only = scan_targets(&lib, &Scope::Folder { path: a.clone(), recursive: true }).unwrap();
        assert_eq!(only.len(), 2);
        let parent = scan_targets(&lib, &Scope::Folder { path: d.join("2026"), recursive: true }).unwrap();
        assert_eq!(parent.len(), 3);
        assert!(scan_targets(&lib, &Scope::Folder { path: d.join("2026"), recursive: false }).unwrap().is_empty());

        // Überspringen nach mtime + Modell
        let model = "m1";
        let scanned = scanned_map(&lib).unwrap();
        assert!(needs_scan(&scanned, x, model));
        let det = Detected { bx: FaceBox { x: 0.1, y: 0.1, w: 0.2, h: 0.2 }, score: 0.9, embedding: unit(&[1.0, 0.0]), sharpness: None, ..Default::default() };
        store_scan(&lib, x, model, std::slice::from_ref(&det)).unwrap();
        let scanned = scanned_map(&lib).unwrap();
        assert!(!needs_scan(&scanned, x, model));
        assert!(needs_scan(&scanned, x, "m2"));
        assert!(needs_scan(&scanned, &Target { mtime: x.mtime + 1, ..x.clone() }, model));
        assert!(is_scanned(&lib, &x.path, x.mtime, model).unwrap());

        // erneuter Scan ersetzt offene Gesichter, behält bestätigte
        store_scan(&lib, x, model, std::slice::from_ref(&det)).unwrap();
        let fs = faces_of_group(&lib, &a, "X").unwrap();
        assert_eq!(fs.len(), 1);
        let (pid, groups) = name_faces(&lib, &[fs[0].id], "Erika").unwrap();
        assert_eq!(groups, vec![(a.clone(), "X".to_string())]);
        let moved = Detected { bx: FaceBox { x: 0.11, y: 0.1, w: 0.2, h: 0.2 }, ..det.clone() };
        let other = Detected { bx: FaceBox { x: 0.6, y: 0.1, w: 0.2, h: 0.2 }, score: 0.8, embedding: unit(&[0.99, 0.05]), sharpness: None, ..Default::default() };
        store_scan(&lib, x, model, &[moved, other]).unwrap();
        let fs = faces_of_group(&lib, &a, "X").unwrap();
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].person_id, Some(pid));
        assert_eq!(fs[0].bx.x, 0.1, "bestätigter Rahmen bleibt");

        // Erika ist auf X schon bestätigt: für das zweite Gesicht dort kein Vorschlag
        assert_eq!(refresh_suggestions(&lib, &SuggestParams::default()).unwrap(), 0);
        // Vorschlag auf einem anderen Bild, Ablehnung wirkt dauerhaft
        let f3 = Detected { bx: FaceBox { x: 0.3, y: 0.6, w: 0.2, h: 0.2 }, score: 0.8, embedding: unit(&[0.98, 0.1]), sharpness: None, ..Default::default() };
        let y = all.iter().find(|t| t.stem == "Y").unwrap();
        store_scan(&lib, y, model, &[f3]).unwrap();
        assert_eq!(refresh_suggestions(&lib, &SuggestParams::default()).unwrap(), 1);
        let sug = suggestions(&lib, Some(pid)).unwrap();
        assert_eq!(sug.len(), 1);
        assert_eq!(persons(&lib).unwrap()[0].suggested, 1);
        reject_suggestions(&lib, &[sug[0].id]).unwrap();
        assert_eq!(refresh_suggestions(&lib, &SuggestParams::default()).unwrap(), 0);
        assert!(!unknown_clusters(&lib).unwrap().is_empty());
        // ausgeblendete Personen bekommen keine Vorschläge
        let f4 = Detected { bx: FaceBox { x: 0.3, y: 0.3, w: 0.2, h: 0.2 }, score: 0.8, embedding: unit(&[0.97, 0.12]), sharpness: None, ..Default::default() };
        let w = all.iter().find(|t| t.stem == "W").unwrap();
        store_scan(&lib, w, model, &[f4]).unwrap();
        assert_eq!(refresh_suggestions(&lib, &SuggestParams::default()).unwrap(), 1);
        set_person_ignored(&lib, pid, true).unwrap();
        assert_eq!(refresh_suggestions(&lib, &SuggestParams::default()).unwrap(), 0);
        set_person_ignored(&lib, pid, false).unwrap();

        // Umbenennen, Zusammenführen
        let ben = get_or_create_person(&lib, "Ben").unwrap();
        assert!(rename_person(&lib, ben, "erika").is_err());
        rename_person(&lib, ben, "Benjamin").unwrap();
        set_person_keywords(&lib, ben, &["Familie".into()]).unwrap();
        merge_persons(&lib, ben, pid).unwrap();
        let ps = persons(&lib).unwrap();
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].keywords, vec!["Familie".to_string()]);
        assert_eq!(ps[0].faces, 1);
        assert!(ps[0].cover.is_some());
        assert_eq!(ps[0].cover_set, None);

        // Personenbild wählen: nur bestätigte Gesichter der Person
        let cover = ps[0].cover.as_ref().unwrap().id;
        let foreign = faces_of_group(&lib, &y.folder, &y.stem).unwrap()[0].id;
        assert!(set_person_cover(&lib, pid, Some(foreign)).is_err());
        set_person_cover(&lib, pid, Some(cover)).unwrap();
        let ps = persons(&lib).unwrap();
        assert_eq!((ps[0].cover_set, ps[0].cover.as_ref().map(|f| f.id)), (Some(cover), Some(cover)));
        // Gesicht nicht mehr bestätigt: zurück auf automatisch
        unassign(&lib, &[cover]).unwrap();
        assert_eq!(persons(&lib).unwrap()[0].cover, None);
        set_person_cover(&lib, pid, None).unwrap();

        // Ordner: anlegen, einordnen, umbenennen, löschen (Personen bleiben)
        let fam = create_person_folder(&lib, "Familie").unwrap();
        let other = create_person_folder(&lib, "Sonstige").unwrap();
        assert!(create_person_folder(&lib, "familie").is_err());
        assert!(rename_person_folder(&lib, other, "FAMILIE").is_err());
        assert_eq!(person_folders(&lib).unwrap().iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Familie", "Sonstige"]);
        set_person_folder(&lib, pid, Some(fam)).unwrap();
        assert_eq!(persons(&lib).unwrap()[0].folder, Some(fam));
        assert!(set_person_folder(&lib, pid, Some(9999)).is_err());
        // Reihenfolge: Personen im Ordner und Ordner selbst
        let cara = get_or_create_person(&lib, "Cara").unwrap();
        let dora = get_or_create_person(&lib, "Dora").unwrap();
        move_person(&lib, cara, Some(fam), None).unwrap();
        move_person(&lib, dora, Some(fam), Some(pid)).unwrap();
        let in_fam = |lib: &Library| persons(lib).unwrap().into_iter().filter(|p| p.folder == Some(fam)).map(|p| p.name).collect::<Vec<_>>();
        assert_eq!(in_fam(&lib), ["Dora", "Erika", "Cara"]);
        move_person(&lib, dora, Some(fam), None).unwrap();
        assert_eq!(in_fam(&lib), ["Erika", "Cara", "Dora"]);
        move_person_folder(&lib, other, Some(fam)).unwrap();
        assert_eq!(person_folders(&lib).unwrap()[0].id, other);
        delete_person(&lib, cara).unwrap();
        delete_person(&lib, dora).unwrap();
        rename_person_folder(&lib, fam, "Meine Familie").unwrap();
        delete_person_folder(&lib, fam).unwrap();
        let ps = persons(&lib).unwrap();
        assert_eq!((ps.len(), ps[0].folder), (1, None));
        assert_eq!(person_folders(&lib).unwrap().len(), 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    fn t<T>(what: &str, f: impl FnOnce() -> T) -> T {
        let s = std::time::Instant::now();
        let r = f();
        eprintln!("{what}: {:?}", s.elapsed());
        r
    }

    /// CSV aller Gesichter mit Schärfe und Größe nach `FOTO_BENCH_OUT\faces.csv` (liest nur
    /// die Ausschnitte im Vorschau-Cache), um [`BLURRY_SHARPNESS`]/[`BLURRY_MAX_WIDTH`] zu prüfen.
    #[test]
    #[ignore]
    fn sharpness_csv() {
        let Some(p) = std::env::var_os("FOTO_BENCH_DB") else { return };
        let out = PathBuf::from(std::env::var_os("FOTO_BENCH_OUT").unwrap());
        std::fs::create_dir_all(&out).unwrap();
        let lib = Library::open(Path::new(&p)).unwrap();
        let faces = query_faces(&lib, "f.embedding IS NOT NULL", []).unwrap();
        let mut csv = String::from("id;state;abs;w;h;score;sugg;crop
");
        for f in &faces {
            let cp = crop_path(Path::new(&f.path), &f.bx);
            let Ok(img) = image::open(&cp) else { continue };
            let g = img.to_luma8();
            csv.push_str(&format!("{};{};{:.2};{:.4};{:.4};{:.3};{:.3};{}
", f.id, f.state, crop_sharpness(&g), f.bx.w, f.bx.h, f.score, f.suggested_score.unwrap_or(0.0), cp.display()));
        }
        std::fs::write(out.join("faces.csv"), csv).unwrap();
    }

    /// Nachmessen + Vorschläge neu berechnen auf einer Library-**Kopie** (`FOTO_BENCH_DB`).
    #[test]
    #[ignore]
    fn backfill_and_refresh() {
        let Some(p) = std::env::var_os("FOTO_BENCH_DB") else { return };
        let lib = Library::open(Path::new(&p)).unwrap();
        let before = suggestions(&lib, None).unwrap().len();
        let mut n = 0;
        t("backfill", || loop {
            match backfill_sharpness(&lib, 500).unwrap() {
                0 => break,
                k => n += k,
            }
        });
        t("refresh", || refresh_suggestions(&lib, &SuggestParams::default()).unwrap());
        let after = suggestions(&lib, None).unwrap().len();
        let blurry: i64 = lib.conn.query_row(
            &format!("SELECT COUNT(*) FROM faces WHERE person_id IS NULL AND state IN ('new','suggested') AND sharpness >= 0 AND sharpness < {BLURRY_SHARPNESS} AND w <= {BLURRY_MAX_WIDTH}"),
            [], |r| r.get(0)).unwrap();
        eprintln!("{n} nachgemessen, {blurry} offene ganz unscharfe kleine Gesichter, Vorschläge {before} → {after}");
        assert_eq!(backfill_sharpness(&lib, 500).unwrap(), 0);
    }

    /// Kontaktbogen aus einer Liste von Ausschnitt-Pfaden (`FOTO_SHEET_LIST`, je Zeile einer) nach `FOTO_SHEET_OUT`.
    #[test]
    #[ignore]
    fn sheet() {
        let Some(list) = std::env::var_os("FOTO_SHEET_LIST") else { return };
        let out = PathBuf::from(std::env::var_os("FOTO_SHEET_OUT").unwrap());
        let text = std::fs::read_to_string(list).unwrap();
        let paths: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).take(48).collect();
        let mut sheet = image::RgbImage::new(8 * 100, 6 * 100);
        for (k, cp) in paths.iter().enumerate() {
            let Ok(im) = image::open(cp.trim()) else { continue };
            let im = im.resize_exact(100, 100, image::imageops::FilterType::Triangle).to_rgb8();
            image::imageops::replace(&mut sheet, &im, (k as i64 % 8) * 100, (k as i64 / 8) * 100);
        }
        sheet.save(out).unwrap();
    }

    /// Zeitmessung auf einer Library-Kopie: `FOTO_BENCH_DB=<pfad> cargo test --release -p fotocore faces::bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn person_ops_timing() {
        let Some(p) = std::env::var_os("FOTO_BENCH_DB") else { return };
        let lib = Library::open(Path::new(&p)).unwrap();
        let ps = t("persons", || persons(&lib).unwrap());
        // Vergleich mit der früheren Abfrage (eine Unterabfrage je Person)
        let fv = crate::hidden::visible_sql("f");
        let old: Vec<(i64, i64, i64, Option<i64>)> = t("persons (alt)", || {
            let mut st = lib.conn.prepare(&format!(
                "SELECT p.id,
                    (SELECT COUNT(*) FROM faces f WHERE f.person_id = p.id AND f.state = 'confirmed' AND {fv}),
                    (SELECT COUNT(*) FROM faces f WHERE f.suggested_id = p.id AND f.state = 'suggested' AND {fv}),
                    COALESCE(
                      (SELECT f.id FROM faces f WHERE f.id = p.cover_face AND f.person_id = p.id AND f.state = 'confirmed' AND {fv}),
                      (SELECT f.id FROM faces f WHERE f.person_id = p.id AND f.state = 'confirmed' AND {fv}
                       ORDER BY (f.embedding IS NOT NULL) DESC, f.w * f.h DESC LIMIT 1))
                 FROM persons p WHERE {} ORDER BY p.sort, p.name COLLATE NOCASE", crate::hidden::person_visible("p")
            )).unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|r| r.unwrap()).collect()
        });
        let new: Vec<(i64, i64, i64, Option<i64>)> = ps.iter().map(|p| (p.id, p.faces, p.suggested, p.cover.as_ref().map(|c| c.id))).collect();
        assert_eq!(old, new);
        let all = t("suggestions(None)", || suggestions(&lib, None).unwrap());
        let pid = ps.iter().max_by_key(|p| p.suggested).map(|p| p.id).unwrap();
        let one = t("suggestions(Some)", || suggestions(&lib, Some(pid)).unwrap());
        eprintln!("{} Personen, {} Vorschläge, {} für eine Person", ps.len(), all.len(), one.len());
        t("unknown_faces", || unknown_faces(&lib).unwrap().len());
        t("person_examples", || person_examples(&lib, 300).unwrap().len());
        let ids: Vec<i64> = one.iter().take(5).map(|f| f.id).collect();
        t("assign 5", || assign(&lib, &ids, pid).unwrap());
        t("persons (danach)", || persons(&lib).unwrap());
        t("refresh_suggestions", || refresh_suggestions(&lib, &SuggestParams::default()).unwrap());
    }
}
