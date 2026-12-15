//! KI-Bewertung der Bildqualität: Datenhaltung, Normierung und Filterfelder.
//!
//! Gerechnet wird in `fotofaces::quality` (ONNX Runtime, nur in fotoLib). Hier liegt, was
//! ohne das Modell auskommt, damit fotoSync, MCP und die Filter die Werte lesen können.
//!
//! **Verfahren** (CLIP-IQA, zero-shot): Ein Bild-Text-Modell (SigLIP, siehe
//! `fotofaces::quality`) vergleicht das Foto mit Gegensatzpaaren wie „a good photo“ /
//! „a bad photo“. Der Anteil des positiven Texts (Softmax über das Paar) ergibt den Rohwert
//! 0–1. Zwei Werte:
//! * **KI-Qualität** – Gesamteindruck, aus dem ganzen Bild (auf 224 px verkleinert).
//! * **KI-Schärfe** – „sharp photo“ / „blurry photo“ auf fünf Ausschnitten des auf 896 px
//!   verkleinerten Bilds (Mitte und vier Viertel); Mittel der zwei schärfsten, damit ein scharfes
//!   Motiv vor unscharfem Hintergrund als scharf gilt.
//!
//! **Normierung** ([`normalize`]): Die Rohwerte liegen bei echten Fotos nur in einem Teil von
//! 0–1 (Qualität etwa 0,05–0,65, Schärfe etwa 0,10–0,85). Sie werden linear auf 0–1 gestreckt
//! und abgeschnitten. Gespeichert werden Roh- und normierte Werte, damit sich die Kalibrierung
//! ohne Neuberechnung ändern lässt ([`renormalize`]).
//!
//! **KI-Gesamtwert** ([`score`], 0–100) = Mittel aus normierter Qualität und Schärfe; er fließt
//! über `quality::combined_score` in den Qualitätsindikator der Galerie ein.
//!
//! **Speicherung**: Tabelle `quality_ai`, eine Zeile je Aufnahme (Ordner + Name), mit
//! untersuchter Datei, deren mtime und der Modellkennung. Ändert sich die Datei oder das Modell,
//! wird die Aufnahme neu berechnet ([`pending`]). Reiner Index, jederzeit neu berechenbar.
//! Bis zur Neuberechnung bleiben die alten Werte stehen (Anzeige und Filter fragen das Modell
//! nicht ab); neue Spalten sind bei alten Zeilen NULL. Gezielt neu berechnen (Foto, Ordner,
//! Album) über [`crate::quality_redo`]: vorgemerkte Aufnahmen gelten als nicht aktuell und
//! kommen in [`pending`] zuerst.
//!
//! **Szene** (zero-shot-Klassifikation, aus demselben Bildvektor des ganzen Bilds): Je Klasse
//! aus [`SCENES`] ein Textvektor (Mittel mehrerer Prompts, `fotofaces/tools/scene_text.py`).
//! Logits = Logit-Scale von SigLIP ([`SCENE_SCALE`] ≈ 117,3) × Kosinus, Softmax über alle
//! Klassen ([`scene_softmax`]; der Logit-Bias des Modells kürzt sich dabei heraus). Gespeichert
//! in `quality_ai`: beste Klasse (`scene`, Schlüssel), deren Anteil (`scene_conf`) und je Klasse
//! der Anteil (`scene_<schlüssel>`, 0–1, Summe 1) für Bereichsfilter wie „Landschaft ≥ 50 %“.
//!
//! **Merkmalsvektor** (für die Suche nach dem Bildinhalt, [`crate::semantic`]): Tabelle `ai_embedding`, je Aufnahme
//! der normierte Bildvektor des ganzen Bilds (SigLIP base/16, 768 Werte) als BLOB aus 768
//! IEEE-754-Halbgenauigkeitszahlen (f16, little-endian, 1536 Bytes, [`encode_f16`]) samt
//! Modellkennung. Eigene Tabelle, damit Abfragen auf `quality_ai` klein bleiben.
//!
//! **Nacktheit** (Filter „Nacktheit (KI)“, zum leichteren Finden von NSFW-Fotos): aus dem
//! gespeicherten Bildvektor, ohne erneuten Modell-Durchlauf ([`nude_prob`]). Textvektoren in
//! `nsfw_text.bin` (`fotofaces/tools/nsfw_text.py`): Zeile 0 = Mittel mehrerer „nackt“-Prompts,
//! danach je Alltagsmotiv (Strand, Badekleidung, Baby, Porträt, Landschaft …) eine eigene Zeile;
//! Softmax wie bei den Szenen, der Anteil von Zeile 0 ist der Wert 0–1. Tabelle `ai_nude`
//! (Ordner, Name, Wert, [`NUDE_VER`]); [`fill_nude`] rechnet fehlende oder veraltete Zeilen nach
//! (nach einem Update in Sekunden für den ganzen Bestand). Setzt nie selbst das Stichwort `nsfw`:
//! Der Filter hilft nur beim Finden, markiert wird von Hand.

use std::path::PathBuf;

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::filter;
use crate::tk;

/// Rohwert-Bereich der KI-Qualität, der auf 0–1 gestreckt wird.
pub const QUALITY_RANGE: (f32, f32) = (0.05, 0.65);
/// Rohwert-Bereich der KI-Schärfe, der auf 0–1 gestreckt wird.
pub const SHARP_RANGE: (f32, f32) = (0.10, 0.85);

/// Sperre, damit nicht zwei fotoLib-Fenster gleichzeitig rechnen.
pub fn try_lock_background() -> Option<std::fs::File> {
    crate::os::try_lock_file("quality-ai.lock")
}

/// Rohwert linear von `range` auf 0–1 strecken und abschneiden.
pub fn normalize(raw: f32, range: (f32, f32)) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    ((raw - range.0) / (range.1 - range.0)).clamp(0.0, 1.0)
}

/// KI-Gesamtwert 0–100 aus normierter Qualität und Schärfe.
pub fn score(quality: f32, sharp: f32) -> f32 {
    (50.0 * (quality.clamp(0.0, 1.0) + sharp.clamp(0.0, 1.0))).clamp(0.0, 100.0)
}

/// Szenen-Klassen: (Schlüssel, Bezeichnung). Reihenfolge = Zeilen von
/// `fotofaces/src/scene_text.bin` (`tools/scene_text.py`). Schlüssel nie umbenennen: sie
/// stehen in der DB (`scene`, Spalten `scene_<schlüssel>`) und in gespeicherten Filtern.
pub const SCENES: [(&str, &str); 11] = [
    ("landscape", tk!("Landschaft/Natur")),
    ("city", tk!("Stadt/Architektur")),
    ("portrait", tk!("Personenaufnahme")),
    ("group", tk!("Gruppe/Menschenmenge")),
    ("food", tk!("Essen")),
    ("animal", tk!("Tier")),
    ("macro", tk!("Makro/Pflanze")),
    ("indoor", tk!("Innenraum")),
    ("document", tk!("Dokument/Screenshot")),
    ("sport", tk!("Sport/Action")),
    ("night", tk!("Nacht/Feuerwerk")),
];

/// Logit-Scale von SigLIP base/16 (`exp(4,765)`, aus `logit_scale` der Originalgewichte
/// `google/siglip-base-patch16-224`) – Temperatur der Softmax über die Szenen.
pub const SCENE_SCALE: f32 = 117.33;

/// Länge des Bildvektors (SigLIP base).
pub const EMBED_DIM: usize = 768;

/// Stand der Nacktheits-Textvektoren; erhöhen, wenn `nsfw_text.bin` neu erzeugt wird, dann rechnet
/// [`fill_nude`] alle Werte nach.
pub const NUDE_VER: i64 = 1;

/// Textvektoren „nackt“ + Gegen-Prompts (Zeilen × [`EMBED_DIM`] f32, little-endian).
static NUDE_TEXT: &[u8] = include_bytes!("nsfw_text.bin");

/// Wahrscheinlichkeit 0–1, dass ein Foto Nacktheit zeigt, aus dem normierten Bildvektor
/// (Softmax über „nackt“ und die Gegen-Prompts). `None` bei falscher Vektorlänge.
pub fn nude_prob(embedding: &[f32]) -> Option<f32> {
    if embedding.len() != EMBED_DIM {
        return None;
    }
    let cos: Vec<f32> = NUDE_TEXT
        .chunks_exact(4 * EMBED_DIM)
        .map(|row| row.chunks_exact(4).zip(embedding).map(|(b, e)| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) * e).sum())
        .collect();
    scene_softmax(&cos).first().copied().filter(|p| p.is_finite())
}

/// Rechnet den Nacktheits-Wert für alle Aufnahmen mit Bildvektor nach, deren Wert fehlt oder zu
/// einem älteren [`NUDE_VER`] gehört. Kurze Transaktionen (je 1000), weil mehrere Programme
/// dieselbe DB öffnen. Gibt die Zahl der berechneten Aufnahmen zurück.
pub fn fill_nude(conn: &Connection) -> Result<usize> {
    ensure_table(conn)?;
    let mut done = 0;
    loop {
        let rows: Vec<(String, String, Vec<u8>)> = {
            let mut st = conn.prepare_cached(
                "SELECT e.folder, e.stem, e.vec FROM ai_embedding e
                 LEFT JOIN ai_nude n ON n.folder = e.folder AND n.stem = e.stem
                 WHERE n.ver IS NULL OR n.ver <> ?1 LIMIT 1000",
            )?;
            st.query_map([NUDE_VER], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        if rows.is_empty() {
            return Ok(done);
        }
        let tx = conn.unchecked_transaction()?;
        for (f, s, v) in &rows {
            // unbrauchbarer Vektor: als 0 ablegen, damit er nicht immer wieder gelesen wird
            let p = nude_prob(&decode_f16(v)).unwrap_or(0.0);
            tx.execute("INSERT OR REPLACE INTO ai_nude (folder, stem, prob, ver) VALUES (?1, ?2, ?3, ?4)", params![f, s, p as f64, NUDE_VER])?;
        }
        tx.commit()?;
        done += rows.len();
    }
}

/// Bezeichnung zu einem Szenen-Schlüssel, in der Oberflächensprache. Die deutsche Bezeichnung
/// in [`SCENES`] ist zugleich der gespeicherte Filterwert (Feld `scene`) und bleibt im MCP.
pub fn scene_label(key: &str) -> Option<&'static str> {
    SCENES.iter().find(|s| s.0 == key).map(|s| crate::i18n::t(s.1))
}

/// Softmax über Kosinus-Ähnlichkeiten (Bild zu Klassen-Textvektoren) mit [`SCENE_SCALE`].
pub fn scene_softmax(cosines: &[f32]) -> Vec<f32> {
    let l: Vec<f32> = cosines.iter().map(|c| if c.is_finite() { SCENE_SCALE * c } else { f32::MIN }).collect();
    let m = l.iter().copied().fold(f32::MIN, f32::max);
    let e: Vec<f32> = l.iter().map(|x| (x - m).exp()).collect();
    let s: f32 = e.iter().sum();
    if s > 0.0 && s.is_finite() { e.iter().map(|x| x / s).collect() } else { vec![0.0; cosines.len()] }
}

/// Wahrscheinlichste Szene: (Index in [`SCENES`], Anteil).
pub fn best_scene(probs: &[f32]) -> Option<(usize, f32)> {
    probs.iter().copied().enumerate().filter(|p| p.1.is_finite()).max_by(|a, b| a.1.total_cmp(&b.1))
}

/// Bildvektor → BLOB: f16 je Wert (IEEE 754 binary16, little-endian, runden auf nächste gerade).
pub fn encode_f16(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| f32_to_f16(*x).to_le_bytes()).collect()
}

/// BLOB → Bildvektor (Umkehr von [`encode_f16`]); ein überzähliges Byte fällt weg.
pub fn decode_f16(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(2).map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]]))).collect()
}

fn f32_to_f16(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let man = b & 0x7f_ffff;
    if exp == 0xff {
        // Unendlich bzw. NaN (NaN bleibt NaN)
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        // subnormal oder 0
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rest = m & ((1 << shift) - 1);
        let mut r = m >> shift;
        if rest > half || (rest == half && r & 1 == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let rest = man & 0x1fff;
    let mut r = ((e as u32) << 10) | (man >> 13);
    if rest > 0x1000 || (rest == 0x1000 && r & 1 == 1) {
        // Übertrag in den Exponenten ist gewollt (bis hin zu Unendlich)
        r += 1;
    }
    sign | r as u16
}

/// Halbgenauigkeitszahl (IEEE 754, Bits) als f32.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let man = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if man == 0 => sign,
        0 => {
            // subnormal: normalisieren
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

/// Spalten, die nach der ersten Fassung der Tabelle hinzukamen (Name, Typ).
fn added_columns() -> Vec<(String, &'static str)> {
    let mut v = vec![("scene".to_string(), "TEXT"), ("scene_conf".to_string(), "REAL")];
    v.extend(SCENES.iter().map(|s| (format!("scene_{}", s.0), "REAL")));
    v
}

/// Legt die Tabellen an bzw. ergänzt fehlende Spalten einer älteren `quality_ai` (ohne
/// Datenverlust). Alle Spalten außer dem Schlüssel sind nullbar (ältere/fremde Zeilen).
pub fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    crate::quality_redo::ensure_table(conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS quality_ai (
            folder      TEXT NOT NULL,
            stem        TEXT NOT NULL,
            path        TEXT,              -- untersuchte Datei
            mtime       INTEGER,           -- deren mtime bei der Berechnung
            model       TEXT,              -- Modellkennung (fotofaces::quality::MODEL_ID)
            quality     REAL,              -- KI-Qualität normiert 0–1
            sharp       REAL,              -- KI-Schärfe normiert 0–1
            quality_raw REAL,
            sharp_raw   REAL,
            score       REAL,              -- KI-Gesamtwert 0–100
            PRIMARY KEY (folder, stem)
        );
        CREATE TABLE IF NOT EXISTS ai_embedding (
            folder TEXT NOT NULL,
            stem   TEXT NOT NULL,
            model  TEXT NOT NULL,          -- wie quality_ai.model
            vec    BLOB NOT NULL,          -- 768 × f16 little-endian, normiert (encode_f16)
            PRIMARY KEY (folder, stem)
        );
        CREATE TABLE IF NOT EXISTS ai_nude (
            folder TEXT NOT NULL,
            stem   TEXT NOT NULL,
            prob   REAL NOT NULL,          -- 0–1 (nude_prob)
            ver    INTEGER NOT NULL,       -- NUDE_VER bei der Berechnung
            PRIMARY KEY (folder, stem)
        );",
    )?;
    let have: Vec<String> = {
        let mut st = conn.prepare_cached("SELECT name FROM pragma_table_info('quality_ai')")?;
        st.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    for (col, ty) in added_columns() {
        if !have.iter().any(|h| h.eq_ignore_ascii_case(&col)) {
            conn.execute_batch(&format!("ALTER TABLE quality_ai ADD COLUMN {col} {ty}"))?;
        }
    }
    Ok(())
}

/// Erkannte Szene einer Aufnahme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneGuess {
    pub key: &'static str,
    /// Deutsche Bezeichnung (Schlüssel, so auch im MCP); Anzeige über [`SceneGuess::title`]
    pub label: &'static str,
    /// Anteil 0–1 der besten Klasse
    pub conf: f32,
}

impl SceneGuess {
    /// Bezeichnung in der Oberflächensprache.
    pub fn title(&self) -> &'static str {
        crate::i18n::t(self.label)
    }
}

/// Gespeicherter KI-Wert einer Aufnahme.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AiRow {
    /// 0–1
    pub quality: f32,
    /// 0–1
    pub sharp: f32,
    /// 0–100
    pub score: f32,
    /// Szene (fehlt bei Werten eines älteren Modells)
    pub scene: Option<SceneGuess>,
}

/// Ergebnis eines Modell-Durchlaufs für eine Aufnahme.
#[derive(Debug, Clone, Copy, Default)]
pub struct Computed<'a> {
    pub quality_raw: f32,
    pub sharp_raw: f32,
    /// Szenen-Anteile in Reihenfolge von [`SCENES`] (leer = keine)
    pub scene: &'a [f32],
    /// Normierter Bildvektor des ganzen Bilds (leer = keiner)
    pub embedding: &'a [f32],
}

/// Speichert Qualität und Schärfe (Rohwerte; normiert wird hier), ohne Szene und Vektor.
pub fn store(conn: &Connection, folder: &str, stem: &str, path: &str, mtime: i64, model: &str, quality_raw: f32, sharp_raw: f32) -> Result<AiRow> {
    store_full(conn, folder, stem, path, mtime, model, &Computed { quality_raw, sharp_raw, ..Default::default() })
}

/// Speichert das ganze Ergebnis eines Durchlaufs in einer Transaktion.
pub fn store_full(conn: &Connection, folder: &str, stem: &str, path: &str, mtime: i64, model: &str, c: &Computed) -> Result<AiRow> {
    if !c.scene.is_empty() && c.scene.len() != SCENES.len() {
        bail!("{} Szenen-Werte statt {}", c.scene.len(), SCENES.len());
    }
    let q = normalize(c.quality_raw, QUALITY_RANGE);
    let s = normalize(c.sharp_raw, SHARP_RANGE);
    let best = best_scene(c.scene);
    let row = AiRow {
        quality: q,
        sharp: s,
        score: score(q, s),
        scene: best.map(|(i, p)| SceneGuess { key: SCENES[i].0, label: SCENES[i].1, conf: p }),
    };
    ensure_table(conn)?;
    let tx = conn.unchecked_transaction()?;
    let cols: String = SCENES.iter().map(|s| format!(", scene_{}", s.0)).collect();
    let marks: String = (0..SCENES.len()).map(|i| format!(", ?{}", 13 + i)).collect();
    let mut args: Vec<rusqlite::types::Value> = vec![
        folder.to_string().into(),
        stem.to_string().into(),
        path.to_string().into(),
        mtime.into(),
        model.to_string().into(),
        (q as f64).into(),
        (s as f64).into(),
        (c.quality_raw as f64).into(),
        (c.sharp_raw as f64).into(),
        (row.score as f64).into(),
        row.scene.map(|x| x.key.to_string()).into(),
        row.scene.map(|x| x.conf as f64).into(),
    ];
    for i in 0..SCENES.len() {
        args.push(c.scene.get(i).map(|p| *p as f64).into());
    }
    tx.execute(
        &format!(
            "INSERT OR REPLACE INTO quality_ai (folder, stem, path, mtime, model, quality, sharp, quality_raw, sharp_raw, score, scene, scene_conf{cols})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12{marks})"
        ),
        rusqlite::params_from_iter(args),
    )?;
    if c.embedding.is_empty() {
        tx.execute("DELETE FROM ai_embedding WHERE folder = ?1 AND stem = ?2", params![folder, stem])?;
        tx.execute("DELETE FROM ai_nude WHERE folder = ?1 AND stem = ?2", params![folder, stem])?;
    } else {
        tx.execute(
            "INSERT OR REPLACE INTO ai_embedding (folder, stem, model, vec) VALUES (?1, ?2, ?3, ?4)",
            params![folder, stem, model, encode_f16(c.embedding)],
        )?;
        // aus dem gespeicherten (f16-)Vektor, damit der Wert genau dem von fill_nude entspricht
        let p = nude_prob(&decode_f16(&encode_f16(c.embedding))).unwrap_or(0.0);
        tx.execute("INSERT OR REPLACE INTO ai_nude (folder, stem, prob, ver) VALUES (?1, ?2, ?3, ?4)", params![folder, stem, p as f64, NUDE_VER])?;
    }
    tx.commit()?;
    crate::quality_redo::clear(conn, folder, stem, crate::quality_redo::Part::Ai)?;
    Ok(row)
}

/// KI-Wert einer Aufnahme (gleich welches Modell).
pub fn get(conn: &Connection, folder: &str, stem: &str) -> Result<Option<AiRow>> {
    ensure_table(conn)?;
    Ok(conn
        .prepare_cached("SELECT quality, sharp, score, scene, scene_conf FROM quality_ai WHERE folder = ?1 AND stem = ?2 AND score IS NOT NULL")?
        .query_row(params![folder, stem], |r| {
            let key: Option<String> = r.get(3)?;
            let conf: Option<f64> = r.get(4)?;
            let scene = key.and_then(|k| SCENES.iter().find(|s| s.0 == k)).map(|s| SceneGuess { key: s.0, label: s.1, conf: conf.unwrap_or(0.0) as f32 });
            Ok(AiRow { quality: r.get::<_, f64>(0)? as f32, sharp: r.get::<_, f64>(1)? as f32, score: r.get::<_, f64>(2)? as f32, scene })
        })
        .optional()?)
}

/// Anteile aller Szenen einer Aufnahme (Reihenfolge [`SCENES`]); `None` ohne Szenen-Ergebnis.
pub fn scene_probs(conn: &Connection, folder: &str, stem: &str) -> Result<Option<Vec<f32>>> {
    ensure_table(conn)?;
    let cols: Vec<String> = SCENES.iter().map(|s| format!("scene_{}", s.0)).collect();
    let sql = format!("SELECT {} FROM quality_ai WHERE folder = ?1 AND stem = ?2 AND scene IS NOT NULL", cols.join(", "));
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params![folder, stem], |r| (0..SCENES.len()).map(|i| Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(0.0) as f32)).collect::<rusqlite::Result<Vec<f32>>>())
        .optional()?)
}

/// Gespeicherter Bildvektor einer Aufnahme: (Modellkennung, 768 Werte).
pub fn embedding(conn: &Connection, folder: &str, stem: &str) -> Result<Option<(String, Vec<f32>)>> {
    ensure_table(conn)?;
    Ok(conn
        .prepare_cached("SELECT model, vec FROM ai_embedding WHERE folder = ?1 AND stem = ?2")?
        .query_row(params![folder, stem], |r| Ok((r.get::<_, String>(0)?, decode_f16(&r.get::<_, Vec<u8>>(1)?))))
        .optional()?)
}

/// Berechnet normierte Werte und Gesamtwert aus den Rohwerten neu (nach Änderung der
/// Kalibrierung). Gibt die Zahl der Zeilen zurück.
pub fn renormalize(conn: &Connection) -> Result<usize> {
    ensure_table(conn)?;
    let rows: Vec<(String, String, f64, f64)> = {
        let mut st = conn.prepare("SELECT folder, stem, quality_raw, sharp_raw FROM quality_ai WHERE quality_raw IS NOT NULL AND sharp_raw IS NOT NULL")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let tx = conn.unchecked_transaction()?;
    for (f, s, qr, sr) in &rows {
        let q = normalize(*qr as f32, QUALITY_RANGE);
        let sh = normalize(*sr as f32, SHARP_RANGE);
        tx.execute(
            "UPDATE quality_ai SET quality = ?3, sharp = ?4, score = ?5 WHERE folder = ?1 AND stem = ?2",
            params![f, s, q as f64, sh as f64, score(q, sh) as f64],
        )?;
    }
    tx.commit()?;
    Ok(rows.len())
}

/// Bedingung „Aufnahme `f` hat einen aktuellen KI-Wert für `model` (Parameter `?1`)“ – und ist
/// nicht zur Neuberechnung vorgemerkt ([`crate::quality_redo`]).
pub(crate) const CURRENT: &str = "(EXISTS (SELECT 1 FROM quality_ai q JOIN files d ON d.path = q.path
     WHERE q.folder = f.folder AND q.stem = f.stem AND q.model = ?1 AND q.mtime = d.mtime)
     AND NOT EXISTS (SELECT 1 FROM quality_redo rq WHERE rq.folder = f.folder AND rq.stem = f.stem AND rq.ai = 1))";

/// Aufnahmen ohne aktuellen KI-Wert: zuerst die zur Neuberechnung vorgemerkten, dann die
/// übrigen (neueste zuerst): (Ordner, Name, Datei, mtime).
/// Je Aufnahme dieselbe Datei wie die klassische Messung (JPG vor PNG vor RAW); Videos nicht.
pub fn pending(conn: &Connection, model: &str, limit: usize) -> Result<Vec<(String, String, PathBuf, i64)>> {
    ensure_table(conn)?;
    let mut keys = crate::quality_redo::queued(conn, crate::quality_redo::Part::Ai, limit)?;
    if keys.len() < limit {
        let sql = format!(
            "SELECT DISTINCT f.folder, f.stem FROM files f
             WHERE f.kind IN ('jpeg', 'png', 'raw')
               AND NOT {CURRENT}
               AND NOT EXISTS (SELECT 1 FROM files v WHERE v.folder = f.folder AND v.stem = f.stem AND v.kind = 'video')
             ORDER BY f.taken DESC LIMIT ?2"
        );
        let rest: Vec<(String, String)> = {
            let mut st = conn.prepare(&sql)?;
            st.query_map(params![model, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
        };
        let have: std::collections::HashSet<(String, String)> = keys.iter().map(|(f, s)| (f.to_lowercase(), s.to_lowercase())).collect();
        let room = limit - keys.len();
        keys.extend(rest.into_iter().filter(|(f, s)| !have.contains(&(f.to_lowercase(), s.to_lowercase()))).take(room));
    }
    let mut out = Vec::new();
    for (folder, stem) in keys {
        let Some(p) = crate::quality::photo_of(conn, &folder, &stem)? else {
            // vorgemerkt, aber nicht mehr in der Library
            crate::quality_redo::clear(conn, &folder, &stem, crate::quality_redo::Part::Ai)?;
            continue;
        };
        let mt: i64 = conn
            .prepare_cached("SELECT mtime FROM files WHERE path = ?1")?
            .query_row([p.to_string_lossy()], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        out.push((folder, stem, p, mt));
    }
    Ok(out)
}

/// Fortschritt über den ganzen Bestand: (mit aktuellem Wert, Fotos insgesamt).
pub fn counts(conn: &Connection, model: &str) -> Result<(usize, usize)> {
    ensure_table(conn)?;
    let base = "FROM (SELECT DISTINCT folder, stem FROM files WHERE kind IN ('jpeg', 'png', 'raw')) f
         WHERE NOT EXISTS (SELECT 1 FROM files v WHERE v.folder = f.folder AND v.stem = f.stem AND v.kind = 'video')";
    let total: i64 = conn.query_row(&format!("SELECT COUNT(*) {base}"), [], |r| r.get(0))?;
    let done: i64 = conn.query_row(&format!("SELECT COUNT(*) {base} AND {CURRENT}"), [model], |r| r.get(0))?;
    Ok((done as usize, total as usize))
}

const FROM: &str = "files x JOIN quality_ai qa ON qa.folder = x.folder AND qa.stem = x.stem";

/// Filterfelder „KI-Qualität“ und „KI-Schärfe“ (0–1, als Prozent angezeigt).
pub static FILTERS: filter::Source = filter::Source {
    ensure: ensure_table,
    fields: &[
        filter::Field {
            key: "ai_quality",
            label: tk!("KI-Qualität"),
            group: filter::GROUP_QUALITY,
            help: tk!("Gesamteindruck laut KI-Modell (SigLIP): 0 % = schwach, 100 % = sehr gut. Berechnet fotoLib im Hintergrund, wenn „KI-Bewertung“ eingeschaltet ist."),
            kind: filter::Kind::Range { format: filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
            from: FROM,
            value: "qa.quality",
        },
        filter::Field {
            key: "ai_sharp",
            label: tk!("KI-Schärfe"),
            group: filter::GROUP_SHARPNESS,
            help: tk!("Schärfe laut KI-Modell (schärfster Bildteil): 0 % = unscharf, 100 % = scharf. Ergänzt die klassisch gemessene Schärfe."),
            kind: filter::Kind::Range { format: filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
            from: FROM,
            value: "qa.sharp",
        },
        filter::Field {
            key: "scene",
            label: tk!("Szene"),
            group: GROUP_SCENE,
            help: tk!("Wahrscheinlichste Szene laut KI-Modell (SigLIP), z. B. Landschaft, Personenaufnahme, Essen. Berechnet fotoLib zusammen mit der KI-Bewertung."),
            kind: filter::Kind::Choice,
            from: FROM,
            value: SCENE_VALUE,
        },
        scene_field("scene_landscape", tk!("Landschaft/Natur"), "qa.scene_landscape"),
        scene_field("scene_city", tk!("Stadt/Architektur"), "qa.scene_city"),
        scene_field("scene_portrait", tk!("Personenaufnahme"), "qa.scene_portrait"),
        scene_field("scene_group", tk!("Gruppe/Menschenmenge"), "qa.scene_group"),
        scene_field("scene_food", tk!("Essen"), "qa.scene_food"),
        scene_field("scene_animal", tk!("Tier"), "qa.scene_animal"),
        scene_field("scene_macro", tk!("Makro/Pflanze"), "qa.scene_macro"),
        scene_field("scene_indoor", tk!("Innenraum"), "qa.scene_indoor"),
        scene_field("scene_document", tk!("Dokument/Screenshot"), "qa.scene_document"),
        scene_field("scene_sport", tk!("Sport/Action"), "qa.scene_sport"),
        scene_field("scene_night", tk!("Nacht/Feuerwerk"), "qa.scene_night"),
        filter::Field {
            key: "ai_nude",
            label: tk!("Nacktheit (KI)"),
            group: GROUP_SCENE,
            help: tk!("Wie wahrscheinlich das Foto Nacktheit zeigt, laut KI-Modell (SigLIP). Hilft, Fotos für die NSFW-Markierung zu finden, z. B. „ab 50 %“; markiert wird nichts automatisch. Nicht fehlerfrei: Strand- und Badefotos können anschlagen, Teilansichten fehlen."),
            kind: filter::Kind::Range { format: filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
            from: "files x JOIN ai_nude nu ON nu.folder = x.folder AND nu.stem = x.stem",
            value: "nu.prob",
        },
    ],
};

/// Abschnitt der Szenen-Filter in Menü und Hilfe.
pub const GROUP_SCENE: &str = tk!("Szene (KI)");

/// SQL: Schlüssel der besten Szene → Bezeichnung (muss zu [`SCENES`] passen, Test unten).
const SCENE_VALUE: &str = "CASE qa.scene WHEN 'landscape' THEN 'Landschaft/Natur' WHEN 'city' THEN 'Stadt/Architektur' \
     WHEN 'portrait' THEN 'Personenaufnahme' WHEN 'group' THEN 'Gruppe/Menschenmenge' WHEN 'food' THEN 'Essen' WHEN 'animal' THEN 'Tier' \
     WHEN 'macro' THEN 'Makro/Pflanze' WHEN 'indoor' THEN 'Innenraum' WHEN 'document' THEN 'Dokument/Screenshot' \
     WHEN 'sport' THEN 'Sport/Action' WHEN 'night' THEN 'Nacht/Feuerwerk' END";

/// Bereichsfeld „Anteil der Szene“ (Schlüssel = Spaltenname).
const fn scene_field(key: &'static str, label: &'static str, value: &'static str) -> filter::Field {
    filter::Field {
        key,
        label,
        group: GROUP_SCENE,
        help: tk!("Anteil dieser Szene laut KI-Modell (0–100 %, alle Szenen zusammen 100 %). Ab etwa 50 % ist die Einordnung recht sicher."),
        kind: filter::Kind::Range { format: filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) },
        from: FROM,
        value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use std::path::Path;

    #[test]
    fn normalize_and_score() {
        assert_eq!(normalize(0.05, QUALITY_RANGE), 0.0);
        assert_eq!(normalize(0.65, QUALITY_RANGE), 1.0);
        assert!((normalize(0.35, QUALITY_RANGE) - 0.5).abs() < 1e-5);
        assert_eq!(normalize(-3.0, SHARP_RANGE), 0.0);
        assert_eq!(normalize(9.0, SHARP_RANGE), 1.0);
        assert_eq!(normalize(f32::NAN, SHARP_RANGE), 0.0);
        assert_eq!(score(1.0, 1.0), 100.0);
        assert_eq!(score(0.5, 0.0), 25.0);
        assert_eq!(score(2.0, -1.0), 50.0);
    }

    fn add(lib: &Library, path: &str, kind: &str, mtime: i64, taken: &str) {
        let p = Path::new(path);
        lib.conn
            .execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, preview_state) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, 'ok')",
                params![
                    path,
                    p.parent().unwrap().to_string_lossy(),
                    p.file_stem().unwrap().to_string_lossy(),
                    p.extension().unwrap().to_string_lossy(),
                    kind,
                    mtime,
                    taken
                ],
            )
            .unwrap();
    }

    #[test]
    fn pending_store_and_invalidate() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        add(&lib, r"C:\F\A.RAF", "raw", 10, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\A.JPG", "jpeg", 11, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\B.RAF", "raw", 12, "2025-01-02T10:00:00");
        add(&lib, r"C:\F\V.MP4", "video", 13, "2025-01-03T10:00:00");
        let p = pending(&lib.conn, "m1", 10).unwrap();
        assert_eq!(p.len(), 2, "{p:?}");
        // neueste zuerst; bei A das JPG
        assert_eq!(p[0].1, "B");
        assert_eq!(p[1].2, Path::new(r"C:\F\A.JPG"));
        assert_eq!(p[1].3, 11);
        assert_eq!(counts(&lib.conn, "m1").unwrap(), (0, 2));

        let r = store(&lib.conn, r"C:\F", "A", r"C:\F\A.JPG", 11, "m1", 0.35, 0.85).unwrap();
        assert!((r.quality - 0.5).abs() < 1e-5 && r.sharp == 1.0 && (r.score - 75.0).abs() < 1e-3);
        assert_eq!(get(&lib.conn, r"C:\F", "A").unwrap(), Some(r));
        assert_eq!(pending(&lib.conn, "m1", 10).unwrap().len(), 1);
        assert_eq!(counts(&lib.conn, "m1").unwrap(), (1, 2));
        // anderes Modell → wieder offen
        assert_eq!(pending(&lib.conn, "m2", 10).unwrap().len(), 2);
        // Datei geändert → wieder offen
        lib.conn.execute(r"UPDATE files SET mtime = 99 WHERE path = 'C:\F\A.JPG'", []).unwrap();
        assert_eq!(pending(&lib.conn, "m1", 10).unwrap().len(), 2);
    }

    #[test]
    fn redo_goes_first_and_keeps_old_value() {
        use crate::quality_redo as redo;
        let lib = Library::open(Path::new(":memory:")).unwrap();
        add(&lib, r"C:\F\A.JPG", "jpeg", 11, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\B.JPG", "jpeg", 12, "2025-01-02T10:00:00");
        add(&lib, r"C:\F\C.JPG", "jpeg", 13, "2025-01-03T10:00:00");
        for (s, mt) in [("A", 11), ("B", 12)] {
            store(&lib.conn, r"C:\F", s, &format!(r"C:\F\{s}.JPG"), mt, "m1", 0.35, 0.85).unwrap();
        }
        assert_eq!(counts(&lib.conn, "m1").unwrap(), (2, 3));
        // A vormerken: nicht mehr aktuell und vor dem neueren C an der Reihe
        redo::queue(&lib.conn, &[(r"C:\F".into(), "A".into())], true, true).unwrap();
        assert_eq!(counts(&lib.conn, "m1").unwrap(), (1, 3));
        let p = pending(&lib.conn, "m1", 10).unwrap();
        assert_eq!(p.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), vec!["A", "C"]);
        assert_eq!(pending(&lib.conn, "m1", 1).unwrap()[0].1, "A");
        // alter Wert bleibt bis zur Neuberechnung sichtbar
        assert!(get(&lib.conn, r"C:\F", "A").unwrap().is_some());
        // Neu gespeichert: Merker weg (klassischer bleibt)
        store(&lib.conn, r"C:\F", "A", r"C:\F\A.JPG", 11, "m1", 0.2, 0.2).unwrap();
        assert_eq!(redo::open_counts(&lib.conn).unwrap(), (1, 0));
        assert_eq!(pending(&lib.conn, "m1", 10).unwrap().iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), vec!["C"]);
        // vorgemerkt, aber aus der Library verschwunden: fällt still weg
        redo::queue(&lib.conn, &[(r"C:\X".into(), "Z".into())], false, true).unwrap();
        assert_eq!(pending(&lib.conn, "m1", 10).unwrap().len(), 1);
        assert_eq!(redo::open_counts(&lib.conn).unwrap(), (1, 0));
    }

    #[test]
    fn renormalize_from_raw() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        store(&lib.conn, "F", "A", "F\\A.JPG", 1, "m", 0.35, 0.475).unwrap();
        lib.conn.execute("UPDATE quality_ai SET quality = 0, sharp = 0, score = 0", []).unwrap();
        assert_eq!(renormalize(&lib.conn).unwrap(), 1);
        let r = get(&lib.conn, "F", "A").unwrap().unwrap();
        assert!((r.quality - 0.5).abs() < 1e-5 && (r.sharp - 0.5).abs() < 1e-5 && (r.score - 50.0).abs() < 1e-3);
    }

    #[test]
    fn softmax_and_best() {
        let p = scene_softmax(&[0.10, 0.10, 0.10]);
        assert!(p.iter().all(|x| (x - 1.0 / 3.0).abs() < 1e-5));
        // 0,02 Kosinus Abstand = 2,35 Logits → deutlich vorn
        let p = scene_softmax(&[0.12, 0.10, 0.08]);
        assert!((p.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!(p[0] > 0.9 && p[1] > p[2], "{p:?}");
        assert_eq!(best_scene(&p).unwrap().0, 0);
        assert_eq!(best_scene(&[]), None);
        // NaN zählt nicht
        let p = scene_softmax(&[f32::NAN, 0.1]);
        assert!(p[0] < 1e-6 && (p[1] - 1.0).abs() < 1e-6, "{p:?}");
    }

    #[test]
    fn f16_roundtrip() {
        for x in [0.0f32, -0.0, 1.0, -1.0, 0.5, 0.1, -0.0333, 65504.0, 6.1e-5, 1e-7, -2.5e-6] {
            let y = decode_f16(&encode_f16(&[x]))[0];
            let tol = (x.abs() * 1e-3).max(6e-8);
            assert!((x - y).abs() <= tol, "{x} → {y}");
        }
        assert_eq!(f32_to_f16(1.0), 0x3c00);
        assert_eq!(f32_to_f16(-2.0), 0xc000);
        assert_eq!(f32_to_f16(1e9), 0x7c00);
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        // Format: 768 Werte → 1536 Bytes, little-endian
        let v: Vec<f32> = (0..EMBED_DIM).map(|i| ((i as f32) * 0.37).sin() / 27.7).collect();
        let b = encode_f16(&v);
        assert_eq!(b.len(), 2 * EMBED_DIM);
        assert_eq!(&encode_f16(&[1.0])[..], &[0x00, 0x3c]);
        let back = decode_f16(&b);
        assert!(v.iter().zip(&back).all(|(a, b)| (a - b).abs() < 1e-4));
    }

    #[test]
    fn scene_value_matches_scenes() {
        for (k, l) in SCENES {
            assert!(SCENE_VALUE.contains(&format!("WHEN '{k}' THEN '{l}'")), "{k}");
            let f = filter::field(&format!("scene_{k}")).unwrap_or_else(|| panic!("Feld scene_{k}"));
            assert_eq!((f.label, f.value), (l, format!("qa.scene_{k}").as_str()));
        }
        // Szene (Auswahl) + je Szene ein Anteil + Nacktheit
        assert_eq!(FILTERS.fields.iter().filter(|f| f.group == GROUP_SCENE).count(), SCENES.len() + 2);
    }

    #[test]
    fn migrate_old_table_and_store_scene() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        // Tabelle der ersten Fassung mit einem alten Ergebnis
        lib.conn
            .execute_batch(
                "DROP TABLE quality_ai; DROP TABLE ai_embedding;
                 CREATE TABLE quality_ai (folder TEXT NOT NULL, stem TEXT NOT NULL, path TEXT, mtime INTEGER, model TEXT,
                   quality REAL, sharp REAL, quality_raw REAL, sharp_raw REAL, score REAL, PRIMARY KEY (folder, stem));
                 INSERT INTO quality_ai VALUES ('C:\\F', 'A', 'C:\\F\\A.JPG', 11, 'alt', 0.5, 1.0, 0.35, 0.85, 75.0);",
            )
            .unwrap();
        ensure_table(&lib.conn).unwrap();
        ensure_table(&lib.conn).unwrap();
        // alter Wert bleibt bis zur Neuberechnung sichtbar, ohne Szene
        let old = get(&lib.conn, r"C:\F", "A").unwrap().unwrap();
        assert_eq!((old.score, old.scene), (75.0, None));
        assert_eq!(scene_probs(&lib.conn, r"C:\F", "A").unwrap(), None);
        add(&lib, r"C:\F\A.JPG", "jpeg", 11, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\B.JPG", "jpeg", 12, "2025-01-02T10:00:00");
        assert_eq!(pending(&lib.conn, "neu", 10).unwrap().len(), 2);

        let mut probs = vec![0.02f32; SCENES.len()];
        probs[0] = 0.8;
        let emb: Vec<f32> = (0..EMBED_DIM).map(|i| if i == 3 { 1.0 } else { 0.0 }).collect();
        let r = store_full(&lib.conn, r"C:\F", "A", r"C:\F\A.JPG", 11, "neu", &Computed { quality_raw: 0.35, sharp_raw: 0.85, scene: &probs, embedding: &emb }).unwrap();
        assert_eq!(r.scene.map(|s| (s.key, s.label)), Some(("landscape", "Landschaft/Natur")));
        assert_eq!(get(&lib.conn, r"C:\F", "A").unwrap(), Some(r));
        let back = scene_probs(&lib.conn, r"C:\F", "A").unwrap().unwrap();
        assert!((back[0] - 0.8).abs() < 1e-6 && (back[1] - 0.02).abs() < 1e-6);
        let (m, v) = embedding(&lib.conn, r"C:\F", "A").unwrap().unwrap();
        assert_eq!((m.as_str(), v.len(), v[3]), ("neu", EMBED_DIM, 1.0));
        assert_eq!(pending(&lib.conn, "neu", 10).unwrap().len(), 1);
        assert!(store_full(&lib.conn, "F", "X", "F\\X.JPG", 1, "neu", &Computed { scene: &[0.5, 0.5], ..Default::default() }).is_err());

        // Filter: Szene als Auswahl und Anteil als Bereich; ohne Ergebnis passt nichts
        store(&lib.conn, r"C:\F", "B", r"C:\F\B.JPG", 12, "neu", 0.3, 0.3).unwrap();
        let stems = |conds: Vec<filter::Cond>| -> String {
            let q = crate::album::Query { conds, ..Default::default() };
            let (cond, args) = q.sql_nsfw(true, false);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems(vec![filter::Cond::one_of("scene", vec!["landschaft/natur".into()])]), "A");
        assert_eq!(stems(vec![filter::Cond::one_of("scene", vec!["Tier".into()])]), "");
        assert_eq!(stems(vec![filter::Cond::range("scene_landscape", Some(0.5), None)]), "A");
        assert_eq!(stems(vec![filter::Cond::range("scene_city", None, Some(0.5))]), "A");
        assert_eq!(filter::field("scene").unwrap().choices(&lib.conn, 10).unwrap(), vec![("Landschaft/Natur".to_string(), 1)]);
        // neu ohne Vektor → alter Vektor fällt weg
        store(&lib.conn, r"C:\F", "A", r"C:\F\A.JPG", 11, "neu", 0.3, 0.3).unwrap();
        assert_eq!(embedding(&lib.conn, r"C:\F", "A").unwrap(), None);
    }

    /// Zeile `i` der Nacktheits-Textvektoren als Bildvektor.
    fn nude_row(i: usize) -> Vec<f32> {
        NUDE_TEXT[i * 4 * EMBED_DIM..(i + 1) * 4 * EMBED_DIM].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    #[test]
    fn nude_prob_separates_text_rows() {
        assert_eq!(NUDE_TEXT.len() % (4 * EMBED_DIM), 0);
        assert!(NUDE_TEXT.len() / (4 * EMBED_DIM) >= 10, "nackt + Gegen-Prompts");
        // Bild = „nackt“-Textvektor → hoch; Bild = ein Gegen-Prompt → niedrig
        assert!(nude_prob(&nude_row(0)).unwrap() > 0.9);
        for i in 1..NUDE_TEXT.len() / (4 * EMBED_DIM) {
            assert!(nude_prob(&nude_row(i)).unwrap() < 0.1, "Gegen-Prompt {i}");
        }
        assert_eq!(nude_prob(&[1.0; 3]), None);
        let p = nude_prob(&[0.0; EMBED_DIM]).unwrap();
        assert!((0.0..=1.0).contains(&p));
    }

    #[test]
    fn nude_stored_filled_and_filtered() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        add(&lib, r"C:\F\N.JPG", "jpeg", 1, "2025-01-01T10:00:00");
        add(&lib, r"C:\F\S.JPG", "jpeg", 2, "2025-01-02T10:00:00");
        add(&lib, r"C:\F\O.JPG", "jpeg", 3, "2025-01-03T10:00:00");
        let nude = nude_row(0);
        let safe = nude_row(10);
        fn c(e: &[f32]) -> Computed<'_> {
            Computed { quality_raw: 0.3, sharp_raw: 0.3, embedding: e, ..Computed::default() }
        }
        store_full(&lib.conn, r"C:\F", "N", r"C:\F\N.JPG", 1, "m", &c(&nude)).unwrap();
        store_full(&lib.conn, r"C:\F", "S", r"C:\F\S.JPG", 2, "m", &c(&safe)).unwrap();
        // O: Ergebnis ohne Vektor → kein Nacktheits-Wert
        store(&lib.conn, r"C:\F", "O", r"C:\F\O.JPG", 3, "m", 0.3, 0.3).unwrap();
        let prob = |stem: &str| -> Option<f64> {
            lib.conn.query_row("SELECT prob FROM ai_nude WHERE stem = ?1", [stem], |r| r.get(0)).optional().unwrap()
        };
        assert!(prob("N").unwrap() > 0.9 && prob("S").unwrap() < 0.1 && prob("O").is_none());
        assert_eq!(fill_nude(&lib.conn).unwrap(), 0, "alles aktuell");

        // Filter „ab 50 %“ findet nur N; „unter 50 %“ nur S (ohne Wert passt nichts)
        let stems = |cond: filter::Cond| -> String {
            let q = crate::album::Query { conds: vec![cond], ..Default::default() };
            let (cond, args) = q.sql_nsfw(true, false);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems(filter::Cond::range("ai_nude", Some(0.5), None)), "N");
        assert_eq!(stems(filter::Cond::range("ai_nude", None, Some(0.5))), "S");

        // Werte fehlen (Bestand vor dem Update) oder sind veraltet → fill_nude rechnet nach
        lib.conn.execute_batch("DELETE FROM ai_nude WHERE stem = 'N'; UPDATE ai_nude SET ver = 0, prob = 0.5 WHERE stem = 'S';").unwrap();
        assert_eq!(fill_nude(&lib.conn).unwrap(), 2);
        assert!(prob("N").unwrap() > 0.9 && prob("S").unwrap() < 0.1);
        assert_eq!(fill_nude(&lib.conn).unwrap(), 0);

        // neu ohne Vektor → Wert fällt weg
        store(&lib.conn, r"C:\F", "N", r"C:\F\N.JPG", 1, "m", 0.3, 0.3).unwrap();
        assert_eq!(prob("N"), None);
    }
}
