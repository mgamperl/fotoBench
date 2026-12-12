//! Doppelte Fotos in der ganzen Library finden und eine Behandlung vorschlagen.
//!
//! Ablauf: Dateien gleicher Größe → Prüfsumme der ersten 64 KiB → Vergleich der ganzen
//! Datei (blake3), sofern die Vorberechnung im Hintergrund sie schon kennt, sonst eine
//! **Stichprobe** (je 64 KiB aus Mitte und Ende; kleine Dateien ganz). Die Stichprobe macht die
//! Suche auf großen Libraries schnell; byte-gleich wird dann vor dem Löschen mit der ganzen
//! Prüfsumme bestätigt ([`verify_before_delete`]). Prüfsummen landen in der Tabelle
//! `file_hashes` (Größe + Änderungszeit als Schlüssel), ein zweiter Lauf liest nur noch
//! geänderte Dateien. Aufnahmen (Ordner + Stamm),
//! die byte-gleiche Dateien teilen, bilden eine Gruppe. Je Gruppe wird eine Aufnahme zum
//! Behalten vorgeschlagen; löschbar sind nur Kopien, deren Bilddateien alle auch in der
//! behaltenen Aufnahme liegen.
//!
//! Zusätzlich **gleiches Bild, andere Datei**: Bilder, die neu gespeichert wurden (gedreht,
//! andere Metadaten, neu komprimiert), erkennt ein Fingerabdruck des Bildinhalts
//! ([`crate::similar`], Tabelle `image_prints`, im Hintergrund vorberechnet). Paare findet
//! ein Index über acht 8-Bit-Teile des pHash (bei höchstens 7 abweichenden Bits stimmt ein
//! Teil sicher überein), vorausgewählt mit einem 16×16-Kleinbild und bestätigt mit einem
//! feineren Blockvergleich (zwischengespeichert in `image_pairs`; im selben Ordner strenger,
//! weil Serienbilder dort liegen). Gruppen wachsen nur, wenn **jedes** Paar bestätigt ist –
//! so verketten sich ähnliche Serienbilder nicht zu einer großen Gruppe. Solche Dateien bekommen eine
//! gemeinsame Inhaltskennung und werden danach wie byte-gleiche behandelt; vor dem Löschen
//! werden die Fingerabdrücke frisch geprüft. Haben beide Aufnahmen RAW-Dateien, die sich
//! unterscheiden, sind es zwei Aufnahmen (Serienbild) und keine Duplikate.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

use crate::library::Library;
use crate::{tk, tr};

const HEAD: usize = 64 * 1024;

/// Läuft gerade eine Suche ([`find`]) in diesem Prozess? Dann ruht die Vorberechnung.
static FINDING: AtomicBool = AtomicBool::new(false);

struct FindingGuard;
impl Drop for FindingGuard {
    fn drop(&mut self) {
        FINDING.store(false, Ordering::SeqCst);
    }
}

/// Eine Aufnahme innerhalb einer Duplikatgruppe.
#[derive(Debug, Clone)]
pub struct Copy {
    pub folder: PathBuf,
    pub stem: String,
    /// Bild-/Videodateien der Aufnahme mit Größe und (falls bekannt) Prüfsumme
    pub files: Vec<(PathBuf, u64, Option<[u8; 32]>)>,
    pub taken: Option<String>,
    pub rating: u8,
    pub pick: i64,
    pub persons: Vec<String>,
    pub keywords: usize,
    pub albums: Vec<String>,
    /// Alle Bilddateien liegen byte-gleich auch in der behaltenen Aufnahme (oder wandern
    /// als fehlendes Format dorthin, siehe [`DupGroup::transfers`]).
    pub covered: bool,
    /// Größte Pixelzahl (Breite, Höhe) der JPG/PNG-Dateien, aus dem Dateikopf gelesen
    pub dims: Option<(u32, u32)>,
}

impl Copy {
    pub fn key(&self) -> String {
        format!("{}\\{}", self.folder.to_string_lossy().to_lowercase(), self.stem.to_lowercase())
    }
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.1).sum()
    }
    pub fn formats(&self) -> String {
        let mut v: Vec<String> = self.files.iter().map(|f| crate::group::ext_label(&f.0)).collect();
        v.sort();
        v.dedup();
        v.join(" + ")
    }
    pub fn primary(&self) -> &Path {
        let media: Vec<&PathBuf> = self.files.iter().map(|f| &f.0).collect();
        media
            .iter()
            .find(|m| m.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "jpg" | "jpeg" | "hif" | "heif" | "heic")))
            .or(media.first())
            .map(|p| p.as_path())
            .unwrap_or(Path::new(""))
    }
    fn hashes(&self) -> HashSet<[u8; 32]> {
        self.files.iter().filter_map(|f| f.2).collect()
    }
    fn pixels(&self) -> u64 {
        self.dims.map_or(0, |(w, h)| w as u64 * h as u64)
    }
    fn has_metadata(&self) -> bool {
        self.rating > 0 || self.pick == 3 || !self.persons.is_empty() || self.keywords > 0 || !self.albums.is_empty()
    }
}

/// Gruppe von Aufnahmen mit (teilweise) gleichem Inhalt.
#[derive(Debug, Clone, Default)]
pub struct DupGroup {
    pub copies: Vec<Copy>,
    /// vorgeschlagene Aufnahme zum Behalten
    pub keep: usize,
    /// Begründung des Vorschlags
    pub reasons: Vec<String>,
    /// Behaltene Aufnahme von Hand gewählt (bleibt, wenn sich die Bevorzugungen ändern)
    pub manual: bool,
    /// Fehlende Formate, die vor dem Löschen zur behaltenen Aufnahme wandern: (Quelle, Ziel)
    pub transfers: Vec<(PathBuf, PathBuf)>,
    /// Bilddateien, die nur über den Bildinhalt zugeordnet sind (gleiches Bild, andere Datei),
    /// mit ihrer echten Prüfsumme (falls bekannt). Leer = alles byte-gleich.
    pub similar: HashMap<PathBuf, Option<[u8; 32]>>,
}

impl DupGroup {
    /// Gehören Kopien nur über den Bildinhalt dazu (nicht byte-gleich)?
    pub fn is_similar(&self) -> bool {
        !self.similar.is_empty()
    }
    /// Ist Kopie `i` nur dem Bild nach gleich der behaltenen (andere Datei)?
    pub fn resaved(&self, i: usize) -> bool {
        if i == self.keep {
            return false;
        }
        let k = &self.copies[self.keep];
        self.copies[i].files.iter().any(|(p, _, h)| {
            let Some(e) = self.similar.get(p) else { return false };
            // byte-gleich, wenn die behaltene dieselbe echte Prüfsumme hat
            !(e.is_some() && k.files.iter().any(|(kp, _, kh)| kh == h && self.similar.get(kp) == Some(e)))
        })
    }
    /// Schlüssel zum Ignorieren: sortierte Aufnahmen
    pub fn key(&self) -> String {
        let mut k: Vec<String> = self.copies.iter().map(|c| c.key()).collect();
        k.sort();
        k.join("|")
    }
    /// Ordner der Kopien, sortiert und ohne Doppelte (Groß-/Kleinschreibung egal). Gruppen mit
    /// denselben Ordnern zeigt fotoLib zusammen, damit man sie auf einmal übernehmen kann.
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = Vec::new();
        for c in &self.copies {
            if !v.iter().any(|f| f.to_string_lossy().eq_ignore_ascii_case(&c.folder.to_string_lossy())) {
                v.push(c.folder.clone());
            }
        }
        v.sort_by_key(|f| f.to_string_lossy().to_lowercase());
        v
    }
    /// Sicher zu übernehmen: Die behaltene Aufnahme liegt in einem bevorzugten Ordner und keine
    /// zu löschende Kopie liegt in einem – aus bevorzugten Ordnern wird also nichts gelöscht.
    /// Ausnahme: Eine Kopie im gleichnamigen Ordner ohne Ereignis neben dem behaltenen
    /// Ereignis-Ordner (`20160701` neben `20160701_Geburt`) darf auch dort weg.
    pub fn is_safe(&self, prefs: &[PathBuf]) -> bool {
        let keep = &self.copies[self.keep].folder;
        preferred_rank(prefs, keep).is_some()
            && self.removable().next().is_some()
            && self.removable().all(|(_, c)| preferred_rank(prefs, &c.folder).is_none() || is_event_variant(keep, &c.folder))
    }
    /// Liegt in einem bevorzugten Ordner die schlechtere Fassung und außerhalb eine bessere?
    /// Dann ist der Tausch der sichere Weg: Die bessere kommt in den bevorzugten Ordner (unter
    /// dem Namen und mit der XMP von dort), nichts verlässt einen bevorzugten Ordner außer der
    /// schlechteren Datei. Bei mehreren bevorzugten Kopien zählt die mit dem besten Rang.
    pub fn safe_upgrade(&self, prefs: &[PathBuf]) -> Option<Upgrade> {
        let mut targets: Vec<(usize, usize)> = self.copies.iter().enumerate().filter_map(|(i, c)| preferred_rank(prefs, &c.folder).map(|r| (r, i))).collect();
        targets.sort();
        targets.into_iter().find_map(|(_, to)| {
            (0..self.copies.len())
                .filter(|&i| preferred_rank(prefs, &self.copies[i].folder).is_none())
                .filter_map(|i| upgrade_plan(self, i, to))
                .max_by_key(|u| (self.copies[u.from].pixels(), self.copies[u.from].bytes()))
        })
    }
    /// Gelöscht werden können: abgedeckte Kopien außer der behaltenen.
    pub fn removable(&self) -> impl Iterator<Item = (usize, &Copy)> {
        self.copies.iter().enumerate().filter(move |(i, c)| *i != self.keep && c.covered)
    }
    pub fn savable_bytes(&self) -> u64 {
        let moved: HashSet<&Path> = self.transfers.iter().map(|t| t.0.as_path()).collect();
        self.removable().map(|(_, c)| c.files.iter().filter(|f| !moved.contains(f.0.as_path())).map(|f| f.1).sum::<u64>()).sum()
    }
    /// Andere Aufnahme behalten: Abdeckung und Ergänzungen neu berechnen. Eine Kopie gilt als
    /// abgedeckt, wenn jede ihrer Dateien byte-gleich in der behaltenen liegt oder ein Format
    /// ist, das der behaltenen fehlt – dieses wandert vor dem Löschen zur behaltenen Aufnahme.
    pub fn set_keep(&mut self, keep: usize) {
        self.keep = keep;
        let k = &self.copies[keep];
        let kh = k.hashes();
        let ext = |p: &Path| p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        // Format → Prüfsumme der Datei, die es bei der behaltenen gibt bzw. ergänzt wird
        // (`None`: Prüfsumme unbekannt, weil die Datei eine einmalige Größe hat – sie gleicht
        // also sicher keiner anderen)
        let mut claimed: HashMap<String, Option<[u8; 32]>> = k.files.iter().map(|f| (ext(&f.0), f.2)).collect();
        let mut transfers = Vec::new();
        let mut covered = vec![false; self.copies.len()];
        for (i, c) in self.copies.iter().enumerate() {
            if i == keep || c.files.is_empty() {
                continue;
            }
            let mut add: Vec<(String, Option<[u8; 32]>, PathBuf)> = Vec::new();
            let ok = c.files.iter().all(|f| {
                let h = f.2;
                if h.is_some_and(|h| kh.contains(&h)) {
                    return true;
                }
                let e = ext(&f.0);
                match claimed.get(&e) {
                    Some(c) => c.is_some() && *c == h,
                    None if add.iter().any(|a| a.0 == e) => false,
                    None => {
                        add.push((e, h, f.0.clone()));
                        true
                    }
                }
            });
            if !ok {
                continue;
            }
            let mut fine = true;
            let mut t = Vec::new();
            for (e, h, src) in add {
                let dest = k.folder.join(format!("{}.{}", k.stem, src.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_default()));
                if dest.exists() {
                    fine = false;
                    break;
                }
                t.push((e, h, src, dest));
            }
            if !fine {
                continue;
            }
            for (e, h, src, dest) in t {
                claimed.insert(e, h);
                transfers.push((src, dest));
            }
            covered[i] = true;
        }
        for (c, v) in self.copies.iter_mut().zip(covered) {
            c.covered = v;
        }
        self.transfers = transfers;
    }
    /// Dateien, die eine zu löschende Kopie beisteuert (bei `copy` liegen).
    pub fn transfers_from(&self, copy: usize) -> Vec<&(PathBuf, PathBuf)> {
        let c = &self.copies[copy];
        self.transfers.iter().filter(|t| c.files.iter().any(|f| f.0 == t.0)).collect()
    }
}

/// Fortschritt der Suche
#[derive(Debug, Clone, Default)]
pub struct Progress {
    /// Deutscher Schlüssel (mit `tk!` markiert); Anzeige über `i18n::t`
    pub phase: &'static str,
    pub done: usize,
    pub total: usize,
}

fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_hashes (
            path  TEXT PRIMARY KEY COLLATE NOCASE,
            size  INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            head  BLOB,
            full  BLOB
         );
         CREATE TABLE IF NOT EXISTS dup_ignored (
            key   TEXT PRIMARY KEY,
            added TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS dup_preferred (
            folder TEXT PRIMARY KEY COLLATE NOCASE,
            prio   INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS image_pairs (
            a    TEXT NOT NULL COLLATE NOCASE,
            b    TEXT NOT NULL COLLATE NOCASE,
            sig  TEXT NOT NULL,
            fine REAL,
            PRIMARY KEY (a, b)
         );
         CREATE TABLE IF NOT EXISTS image_prints (
            path   TEXT PRIMARY KEY COLLATE NOCASE,
            size   INTEGER NOT NULL,
            mtime  INTEGER NOT NULL,
            phash  INTEGER,
            tiny   BLOB,
            aspect INTEGER,
            width  INTEGER,
            height INTEGER
         );",
    )?;
    // Albumzuordnung je Aufnahme (der Primärschlüssel beginnt mit album_id)
    conn.execute_batch("CREATE INDEX IF NOT EXISTS album_items_group ON album_items(folder, stem)")?;
    // Stichproben-Prüfsumme (neu): alte DBs bekommen die Spalte nachgerüstet
    let has_sample = conn.prepare("SELECT 1 FROM pragma_table_info('file_hashes') WHERE name = 'sample'")?.exists([])?;
    if !has_sample {
        conn.execute_batch("ALTER TABLE file_hashes ADD COLUMN sample BLOB")?;
    }
    // Testfassungen der Tabelle (ohne Kleinbild/Pixelmaße) verwerfen – reiner Zwischenspeicher
    let has_tiny = conn.prepare("SELECT 1 FROM pragma_table_info('image_prints') WHERE name = 'tiny'")?.exists([])?;
    let has_width = conn.prepare("SELECT 1 FROM pragma_table_info('image_prints') WHERE name = 'width'")?.exists([])?;
    if !(has_tiny && has_width) {
        conn.execute_batch(
            "DROP TABLE IF EXISTS image_prints;
             CREATE TABLE image_prints (path TEXT PRIMARY KEY COLLATE NOCASE, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
               phash INTEGER, tiny BLOB, aspect INTEGER, width INTEGER, height INTEGER);",
        )?;
    }
    Ok(())
}

struct FileRow {
    path: PathBuf,
    folder: PathBuf,
    stem: String,
    size: u64,
    mtime: i64,
}

/// Bilddatei für den Vergleich des Bildinhalts. `print`: `None` = noch nicht berechnet,
/// `Some(None)` = Format nicht lesbar.
struct PrintRow {
    path: PathBuf,
    folder: PathBuf,
    stem: String,
    size: u64,
    mtime: i64,
    print: Option<Option<crate::similar::Print>>,
    /// Pixelmaße aus dem Dateikopf (mit dem Fingerabdruck gespeichert)
    dims: Option<(u32, u32)>,
}

/// Ergebnis für eine Datei: Fingerabdruck (falls lesbar) und Pixelmaße
type Printed = (Option<crate::similar::Print>, Option<(u32, u32)>);

fn print_candidates(conn: &Connection) -> Result<Vec<PrintRow>> {
    let mut st = conn.prepare(
        "SELECT f.path, f.folder, f.stem, f.size, f.mtime, p.size, p.mtime, p.phash, p.tiny, p.aspect, p.width, p.height FROM files f
         LEFT JOIN image_prints p ON p.path = f.path
         WHERE f.kind IN ('jpeg', 'png', 'heif') AND f.size > 0
         ORDER BY f.path",
    )?;
    let rows = st.query_map([], |r| {
        let size = r.get::<_, i64>(3)? as u64;
        let mtime: i64 = r.get(4)?;
        let (w, h): (Option<i64>, Option<i64>) = (r.get(10)?, r.get(11)?);
        // ohne Pixelmaße (frühe Fassung) neu berechnen
        let fresh = r.get::<_, Option<i64>>(5)? == Some(size as i64) && r.get::<_, Option<i64>>(6)? == Some(mtime);
        let dims = match (w, h) {
            (Some(w), Some(h)) if fresh && w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        };
        let print = if fresh {
            let ph: Option<i64> = r.get(7)?;
            let tiny = tiny_blob(r.get(8)?);
            let aspect: Option<i64> = r.get(9)?;
            Some(match (ph, tiny, aspect) {
                (Some(ph), Some(tiny), Some(a)) => Some(crate::similar::Print { phash: ph as u64, tiny, aspect: a as u32 }),
                _ => None,
            })
        } else {
            None
        };
        Ok(PrintRow { path: PathBuf::from(r.get::<_, String>(0)?), folder: PathBuf::from(r.get::<_, String>(1)?), stem: r.get(2)?, size, mtime, print, dims })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Fingerabdrücke speichern (`None` = nicht lesbar, wird nicht erneut versucht, solange
/// sich die Datei nicht ändert). Dateien, die sich beim Lesen geändert haben, bleiben weg.
fn store_prints(conn: &Connection, rows: &[(&PrintRow, Printed)]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut st = tx.prepare(
            "INSERT INTO image_prints (path, size, mtime, phash, tiny, aspect, width, height) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, phash = excluded.phash,
               tiny = excluded.tiny, aspect = excluded.aspect, width = excluded.width, height = excluded.height",
        )?;
        for (r, (p, d)) in rows {
            if mtime_of(&r.path) != Some((r.size, r.mtime)) {
                continue;
            }
            st.execute(params![
                r.path.to_string_lossy(),
                r.size as i64,
                r.mtime,
                p.map(|p| p.phash as i64),
                p.map(|p| p.tiny.to_vec()),
                p.map(|p| p.aspect as i64),
                d.map(|d| d.0 as i64).unwrap_or(0),
                d.map(|d| d.1 as i64).unwrap_or(0)
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Fingerabdruck und Pixelmaße einer Datei: Ergebnis `None` = Lesefehler (später erneut),
/// Fingerabdruck `None` = Format nicht lesbar.
fn print_file(p: &Path) -> Option<Printed> {
    let print = crate::similar::compute(p).map_err(|e| log::debug!("Fingerabdruck {}: {e:#}", p.display())).ok()?;
    let dims = crate::similar::dimensions(p);
    Some((print, dims))
}

/// Fingerabdruck aus dem Zwischenspeicher, wenn die Datei unverändert ist, sonst neu berechnet.
fn print_cached(conn: &Connection, p: &Path) -> Option<crate::similar::Print> {
    let (size, mtime) = mtime_of(p)?;
    let row: Option<(i64, i64, Option<i64>, Option<Vec<u8>>, Option<i64>)> = conn
        .query_row("SELECT size, mtime, phash, tiny, aspect FROM image_prints WHERE path = ?1", [p.to_string_lossy()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()
        .ok()
        .flatten();
    if let Some((s, m, Some(ph), dh, Some(a))) = row
        && s as u64 == size
        && m == mtime
        && let Some(tiny) = tiny_blob(dh)
    {
        return Some(crate::similar::Print { phash: ph as u64, tiny, aspect: a as u32 });
    }
    crate::similar::compute(p).ok().flatten()
}

/// Paare mit gleichem Bildinhalt (Indizes in `prints`). Index über acht 8-Bit-Teile des pHash:
/// Bei höchstens 7 abweichenden Bits stimmt mindestens ein Teil überein.
fn similar_pairs(prints: &[crate::similar::Print]) -> Vec<(usize, usize)> {
    let mut index: HashMap<(u8, u8), Vec<usize>> = HashMap::new();
    for (i, p) in prints.iter().enumerate() {
        for b in 0..8u8 {
            index.entry((b, (p.phash >> (8 * b)) as u8)).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    for v in index.values() {
        for (k, &a) in v.iter().enumerate() {
            for &b in &v[k + 1..] {
                if prints[a].same_image(&prints[b]) {
                    out.push((a.min(b), a.max(b)));
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Schlüssel einer Aufnahme (Ordner + Stamm, klein geschrieben)
fn shot_key(folder: &Path, stem: &str) -> String {
    format!("{}\\{}", folder.to_string_lossy().to_lowercase(), stem.to_lowercase())
}

fn mtime_of(p: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len(), t))
}

fn hash_head(p: &Path) -> Option<[u8; 32]> {
    let mut f = std::fs::File::open(p).ok()?;
    let mut buf = vec![0u8; HEAD];
    let mut n = 0;
    while n < HEAD {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    Some(*blake3::hash(&buf[..n]).as_bytes())
}

fn hash_full(p: &Path) -> Option<[u8; 32]> {
    crate::resort::hash_file(p).ok().map(|h| *h.as_bytes())
}

/// Stichprobe: je 64 KiB aus Mitte und Ende (der Anfang ist schon über die Kopfprüfsumme
/// verglichen). Dateien bis 192 KiB werden ganz gelesen – dort ist die Stichprobe exakt.
fn hash_sample(p: &Path) -> Option<[u8; 32]> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let mut h = blake3::Hasher::new();
    h.update(b"sample1");
    if len <= 3 * HEAD as u64 {
        let mut all = Vec::with_capacity(len as usize);
        f.read_to_end(&mut all).ok()?;
        h.update(&all);
    } else {
        let mut buf = vec![0u8; HEAD];
        for at in [len / 2 - HEAD as u64 / 2, len - HEAD as u64] {
            f.seek(SeekFrom::Start(at)).ok()?;
            f.read_exact(&mut buf).ok()?;
            h.update(&buf);
        }
    }
    Some(*h.finalize().as_bytes())
}

fn tiny_blob(v: Option<Vec<u8>>) -> Option<[u8; crate::similar::TINY * crate::similar::TINY]> {
    v.and_then(|b| b.as_slice().try_into().ok())
}

fn blob32(v: Option<Vec<u8>>) -> Option<[u8; 32]> {
    v.and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
}

/// Wendet `f` parallel auf `todo` an; Ergebnis in der Reihenfolge von `todo`.
fn hash_parallel<T: Send>(todo: &[PathBuf], f: fn(&Path) -> Option<T>, cancel: &AtomicBool, tick: impl FnMut(usize)) -> Vec<Option<T>> {
    par_map(todo, &|p: &PathBuf| f(p), cancel, tick)
}

/// Wendet `f` parallel auf `todo` an (2–6 Threads); Ergebnis in der Reihenfolge von `todo`.
fn par_map<I: Sync, T: Send>(todo: &[I], f: &(dyn Fn(&I) -> Option<T> + Sync), cancel: &AtomicBool, mut tick: impl FnMut(usize)) -> Vec<Option<T>> {
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let out: Vec<std::sync::Mutex<Option<T>>> = (0..todo.len()).map(|_| std::sync::Mutex::new(None)).collect();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 6);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= todo.len() {
                    break;
                }
                *out[i].lock().unwrap() = f(&todo[i]);
                done.fetch_add(1, Ordering::Relaxed);
            });
        }
        loop {
            let d = done.load(Ordering::Relaxed);
            tick(d);
            if d >= todo.len() || cancel.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    out.into_iter().map(|m| m.into_inner().unwrap()).collect()
}

/// Sucht Duplikate in der Library. Ausgeblendete Ordner bleiben außen vor (außer
/// [`crate::hidden::revealed`]), ebenso ignorierte Gruppen.
pub fn find(lib: &Library, cancel: &AtomicBool, mut progress: impl FnMut(Progress)) -> Result<Vec<DupGroup>> {
    FINDING.store(true, Ordering::SeqCst);
    let _guard = FindingGuard;
    let conn = &lib.conn;
    ensure_tables(conn)?;
    let hidden = if crate::hidden::revealed() { crate::hidden::Hidden::default() } else { crate::hidden::Hidden::load(conn)? };
    // Dauer der Abschnitte fürs Protokoll (große Libraries)
    let t0 = std::time::Instant::now();
    let mut times: Vec<(&str, f32)> = Vec::new();
    let mut lap = |name: &'static str, t: &mut std::time::Instant| {
        times.push((name, t.elapsed().as_secs_f32()));
        *t = std::time::Instant::now();
    };
    let mut t = t0;

    // 1. alle Bild-/Videodateien, nach Größe
    progress(Progress { phase: tk!("Dateien lesen"), done: 0, total: 0 });
    let mut by_size: HashMap<u64, Vec<FileRow>> = HashMap::new();
    // RAW-Dateien je Aufnahme (Serienbilder erkennen: verschiedene RAWs = verschiedene Aufnahmen)
    let mut shot_raws: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT path, folder, stem, size, mtime, kind FROM files WHERE kind != 'other' AND size > 0")?;
        let rows = st.query_map([], |r| {
            Ok((
                FileRow {
                    path: PathBuf::from(r.get::<_, String>(0)?),
                    folder: PathBuf::from(r.get::<_, String>(1)?),
                    stem: r.get(2)?,
                    size: r.get::<_, i64>(3)? as u64,
                    mtime: r.get(4)?,
                },
                r.get::<_, String>(5)? == "raw",
            ))
        })?;
        for row in rows {
            let (row, raw) = row?;
            if hidden.file_hidden(&row.path) {
                continue;
            }
            if raw {
                shot_raws.entry(shot_key(&row.folder, &row.stem)).or_default().push(row.path.to_string_lossy().to_lowercase());
            }
            by_size.entry(row.size).or_default().push(row);
        }
    }
    let mut cand: Vec<FileRow> = by_size.into_values().filter(|v| v.len() > 1).flatten().collect();
    cand.sort_by(|a, b| a.path.cmp(&b.path));
    let n_cand = cand.len();

    // 2. Cache lesen
    type Cached = (u64, i64, Option<[u8; 32]>, Option<[u8; 32]>, Option<[u8; 32]>);
    let mut cache: HashMap<String, Cached> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT path, size, mtime, head, full, sample FROM file_hashes")?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)?, blob32(r.get(3)?), blob32(r.get(4)?), blob32(r.get(5)?)))
        })?;
        for row in rows {
            let (p, s, m, h, f, x) = row?;
            cache.insert(p.to_lowercase(), (s, m, h, f, x));
        }
    }
    let cached = |row: &FileRow| -> Option<&Cached> { cache.get(&row.path.to_string_lossy().to_lowercase()).filter(|c| c.0 == row.size && c.1 == row.mtime) };
    let mut heads: Vec<Option<[u8; 32]>> = cand.iter().map(|r| cached(r).and_then(|c| c.2)).collect();
    let fulls: Vec<Option<[u8; 32]>> = cand.iter().map(|r| cached(r).and_then(|c| c.3)).collect();
    let mut samples: Vec<Option<[u8; 32]>> = cand.iter().map(|r| cached(r).and_then(|c| c.4)).collect();

    let store = |conn: &Connection, rows: &[&FileRow], heads: &[Option<[u8; 32]>], fulls: &[Option<[u8; 32]>]| -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare(
                "INSERT INTO file_hashes (path, size, mtime, head, full) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, head = excluded.head,
                   full = COALESCE(excluded.full, CASE WHEN file_hashes.size = excluded.size AND file_hashes.mtime = excluded.mtime THEN file_hashes.full END),
                   sample = CASE WHEN file_hashes.size = excluded.size AND file_hashes.mtime = excluded.mtime THEN file_hashes.sample END",
            )?;
            for ((r, h), f) in rows.iter().zip(heads).zip(fulls) {
                if h.is_some() || f.is_some() {
                    st.execute(params![r.path.to_string_lossy(), r.size as i64, r.mtime, h.map(|h| h.to_vec()), f.map(|f| f.to_vec())])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    };

    lap("lesen", &mut t);

    // 3. Kopfprüfsummen der noch unbekannten
    let todo_idx: Vec<usize> = (0..cand.len()).filter(|&i| heads[i].is_none() && fulls[i].is_none()).collect();
    if !todo_idx.is_empty() {
        let paths: Vec<PathBuf> = todo_idx.iter().map(|&i| cand[i].path.clone()).collect();
        let n = paths.len();
        let res = hash_parallel(&paths, hash_head, cancel, |d| progress(Progress { phase: tk!("Dateianfänge vergleichen"), done: d, total: n }));
        for (k, &i) in todo_idx.iter().enumerate() {
            heads[i] = res[k];
        }
        let rows: Vec<&FileRow> = todo_idx.iter().map(|&i| &cand[i]).collect();
        let h: Vec<_> = todo_idx.iter().map(|&i| heads[i]).collect();
        let f: Vec<_> = todo_idx.iter().map(|_| None).collect();
        store(conn, &rows, &h, &f)?;
    }
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("abgebrochen");
    }

    // 4. Größe + Kopf gleich: ganze Prüfsumme, wenn die Vorberechnung sie für alle Dateien des
    //    Topfs kennt, sonst Stichprobe (schnell; byte-gleich bestätigt erst das Löschen)
    let mut by_head: HashMap<(u64, [u8; 32]), Vec<usize>> = HashMap::new();
    for i in 0..cand.len() {
        if let Some(h) = heads[i] {
            by_head.entry((cand[i].size, h)).or_default().push(i);
        }
    }
    let mut keys: Vec<Option<[u8; 32]>> = vec![None; cand.len()];
    let mut need: Vec<usize> = Vec::new();
    for v in by_head.values().filter(|v| v.len() > 1) {
        if v.iter().all(|&i| fulls[i].is_some()) {
            for &i in v {
                keys[i] = fulls[i];
            }
        } else {
            need.extend(v.iter().copied().filter(|&i| samples[i].is_none()));
        }
    }
    need.sort();
    if !need.is_empty() {
        let n = need.len();
        // in Blöcken, damit ein Abbruch den Fortschritt nicht verliert
        for (b, chunk) in need.chunks(500).enumerate() {
            let paths: Vec<PathBuf> = chunk.iter().map(|&i| cand[i].path.clone()).collect();
            let base = b * 500;
            let res = hash_parallel(&paths, hash_sample, cancel, |d| progress(Progress { phase: tk!("Dateien vergleichen"), done: base + d, total: n }));
            for (k, &i) in chunk.iter().enumerate() {
                samples[i] = res[k];
            }
            let tx = conn.unchecked_transaction()?;
            {
                let mut st = tx.prepare("UPDATE file_hashes SET sample = ?2 WHERE path = ?1 AND size = ?3 AND mtime = ?4")?;
                for &i in chunk {
                    if let Some(x) = samples[i] {
                        st.execute(params![cand[i].path.to_string_lossy(), x.to_vec(), cand[i].size as i64, cand[i].mtime])?;
                    }
                }
            }
            tx.commit()?;
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("abgebrochen");
            }
        }
    }
    for v in by_head.values().filter(|v| v.len() > 1) {
        if !v.iter().all(|&i| fulls[i].is_some()) {
            for &i in v {
                keys[i] = samples[i];
            }
        }
    }
    lap("prüfsummen", &mut t);

    // 4b. Gleiches Bild, andere Datei: Fingerabdrücke des Bildinhalts (fehlende jetzt berechnen)
    let mut prows = print_candidates(conn)?;
    prows.retain(|r| !hidden.file_hidden(&r.path));
    let todo: Vec<usize> = (0..prows.len()).filter(|&i| prows[i].print.is_none()).collect();
    if !todo.is_empty() {
        let n = todo.len();
        for (b, chunk) in todo.chunks(200).enumerate() {
            let paths: Vec<PathBuf> = chunk.iter().map(|&i| prows[i].path.clone()).collect();
            let base = b * 200;
            let res = hash_parallel(&paths, print_file, cancel, |d| progress(Progress { phase: tk!("Bildinhalte vergleichen"), done: base + d, total: n }));
            for (k, &i) in chunk.iter().enumerate() {
                if let Some((p, d)) = res[k] {
                    prows[i].print = Some(p);
                    prows[i].dims = d;
                }
            }
            let rows: Vec<(&PrintRow, Printed)> = chunk.iter().filter_map(|&i| prows[i].print.map(|p| (&prows[i], (p, prows[i].dims)))).collect();
            store_prints(conn, &rows)?;
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("abgebrochen");
            }
        }
    }
    let dims_cache: HashMap<String, (u32, u32)> = prows.iter().filter_map(|r| r.dims.map(|d| (r.path.to_string_lossy().to_lowercase(), d))).collect();
    // echte Prüfsummen (für „byte-gleich?“ und die RAW-Regel)
    let exact: HashMap<String, [u8; 32]> = (0..cand.len()).filter_map(|i| keys[i].map(|k| (cand[i].path.to_string_lossy().to_lowercase(), k))).collect();
    let raws_differ = |a: &str, b: &str| -> bool {
        match (shot_raws.get(a), shot_raws.get(b)) {
            (Some(ra), Some(rb)) => !ra.iter().any(|x| exact.get(x).is_some_and(|hx| rb.iter().any(|y| exact.get(y) == Some(hx)))),
            _ => false,
        }
    };
    let with_print: Vec<usize> = (0..prows.len()).filter(|&i| matches!(prows[i].print, Some(Some(_)))).collect();
    let prints: Vec<crate::similar::Print> = with_print.iter().filter_map(|&i| prows[i].print.flatten()).collect();
    let sim_pairs: Vec<(usize, usize)> = similar_pairs(&prints)
        .into_iter()
        .map(|(a, b)| (with_print[a], with_print[b]))
        .filter(|&(a, b)| {
            let (ra, rb) = (&prows[a], &prows[b]);
            let (ka, kb) = (shot_key(&ra.folder, &ra.stem), shot_key(&rb.folder, &rb.stem));
            let (ea, eb) = (exact.get(&ra.path.to_string_lossy().to_lowercase()), exact.get(&rb.path.to_string_lossy().to_lowercase()));
            ka != kb && !(ea.is_some() && ea == eb) && !raws_differ(&ka, &kb)
        })
        .collect();
    // Feinprüfung der Kandidaten (zwischengespeichert; Schlüssel: Pfade + Größe/Änderungszeit)
    let sig = |i: usize| format!("{}:{}", prows[i].size, prows[i].mtime);
    let low = |i: usize| prows[i].path.to_string_lossy().to_lowercase();
    let mut fine_cache: HashMap<(String, String), (String, Option<f64>)> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT a, b, sig, fine FROM image_pairs")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<f64>>(3)?)))?;
        for row in rows {
            let (a, b, s, f) = row?;
            fine_cache.insert((a.to_lowercase(), b.to_lowercase()), (s, f));
        }
    }
    let pair_key = |a: usize, b: usize| -> ((String, String), String) {
        let (x, y) = if low(a) <= low(b) { (a, b) } else { (b, a) };
        ((low(x), low(y)), format!("{}|{}", sig(x), sig(y)))
    };
    let mut fine: Vec<Option<Option<f64>>> = sim_pairs
        .iter()
        .map(|&(a, b)| {
            let (k, s) = pair_key(a, b);
            fine_cache.get(&k).filter(|c| c.0 == s).map(|c| c.1)
        })
        .collect();
    let todo: Vec<usize> = (0..sim_pairs.len()).filter(|&k| fine[k].is_none()).collect();
    if !todo.is_empty() {
        let n = todo.len();
        for (bi, chunk) in todo.chunks(200).enumerate() {
            let items: Vec<(PathBuf, PathBuf)> = chunk.iter().map(|&k| (prows[sim_pairs[k].0].path.clone(), prows[sim_pairs[k].1].path.clone())).collect();
            let base = bi * 200;
            let res = par_map(&items, &|(a, b): &(PathBuf, PathBuf)| Some(crate::similar::fine_distance(a, b).map(|d| d as f64)), cancel, |d| {
                progress(Progress { phase: tk!("Bildpaare genau prüfen"), done: base + d, total: n })
            });
            let tx = conn.unchecked_transaction()?;
            {
                let mut st = tx.prepare("INSERT OR REPLACE INTO image_pairs (a, b, sig, fine) VALUES (?1, ?2, ?3, ?4)")?;
                for (j, &k) in chunk.iter().enumerate() {
                    if let Some(f) = res[j] {
                        fine[k] = Some(f);
                        let ((a, b), s) = pair_key(sim_pairs[k].0, sim_pairs[k].1);
                        st.execute(params![a, b, s, f])?;
                    }
                }
            }
            tx.commit()?;
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("abgebrochen");
            }
        }
    }
    // bestätigte Paare, das ähnlichste zuerst (für das Zusammenführen ohne Ketten)
    let mut sim_pairs: Vec<(usize, usize, f64)> = sim_pairs
        .iter()
        .zip(&fine)
        .filter_map(|(&(a, b), f)| {
            let f = (*f)??;
            let same_folder = prows[a].folder.to_string_lossy().eq_ignore_ascii_case(&prows[b].folder.to_string_lossy());
            crate::similar::confirmed(f as f32, same_folder).then_some((a, b, f))
        })
        .collect();
    sim_pairs.sort_by(|x, y| x.2.total_cmp(&y.2));
    lap("bildinhalte", &mut t);
    progress(Progress { phase: tk!("Gruppen bilden"), done: 0, total: 0 });

    // 5. Aufnahmen verbinden, die gleiche Dateien teilen (Union-Find)
    let mut gid: HashMap<String, usize> = HashMap::new();
    let mut gkey: Vec<(PathBuf, String)> = Vec::new();
    let mut parent: Vec<usize> = Vec::new();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let mut by_full: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
    for i in 0..cand.len() {
        if let Some(f) = keys[i] {
            by_full.entry(f).or_default().push(i);
        }
    }
    let mut file_hash: HashMap<String, [u8; 32]> = HashMap::new();
    for (h, idx) in &by_full {
        if idx.len() < 2 {
            continue;
        }
        let mut groups = Vec::new();
        for &i in idx {
            let r = &cand[i];
            file_hash.insert(r.path.to_string_lossy().to_lowercase(), *h);
            let k = shot_key(&r.folder, &r.stem);
            let g = *gid.entry(k).or_insert_with(|| {
                gkey.push((r.folder.clone(), r.stem.clone()));
                parent.push(parent.len());
                parent.len() - 1
            });
            groups.push(g);
        }
        for w in groups.windows(2) {
            let (a, b) = (root(&mut parent, w[0]), root(&mut parent, w[1]));
            if a != b {
                parent[a] = b;
            }
        }
    }
    // Gleiches Bild, andere Datei: Inhaltsklassen (Knoten = echte Prüfsumme mit Partnern, sonst
    // der Pfad) verbinden; alle Dateien einer Klasse bekommen eine gemeinsame Kennung
    let mut similar_exact: HashMap<String, Option<[u8; 32]>> = HashMap::new();
    if !sim_pairs.is_empty() {
        let node = |i: usize| -> String {
            let p = prows[i].path.to_string_lossy().to_lowercase();
            match exact.get(&p) {
                Some(h) if by_full.get(h).is_some_and(|v| v.len() > 1) => format!("h{}", blake3::Hash::from(*h).to_hex()),
                _ => format!("p{p}"),
            }
        };
        let mut nid: HashMap<String, usize> = HashMap::new();
        let mut np: Vec<usize> = Vec::new();
        // Knoten je Klasse (Wurzel → Mitglieder) und bestätigte Knotenpaare
        let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut ok: HashSet<(usize, usize)> = HashSet::new();
        let mut ids_of: Vec<[usize; 2]> = Vec::new();
        for &(a, b, _) in &sim_pairs {
            let mut ids = [0usize; 2];
            for (k, i) in [a, b].into_iter().enumerate() {
                ids[k] = *nid.entry(node(i)).or_insert_with(|| {
                    np.push(np.len());
                    members.insert(np.len() - 1, vec![np.len() - 1]);
                    np.len() - 1
                });
            }
            ok.insert((ids[0], ids[1]));
            ok.insert((ids[1], ids[0]));
            ids_of.push(ids);
        }
        for (pi, &(a, b, _)) in sim_pairs.iter().enumerate() {
            let ids = ids_of[pi];
            let (x, y) = (root(&mut np, ids[0]), root(&mut np, ids[1]));
            if x == y {
                continue;
            }
            // nur zusammenführen, wenn jedes Knotenpaar über die Klassen hinweg bestätigt ist
            let all = members[&x].iter().all(|m| members[&y].iter().all(|n| ok.contains(&(*m, *n))));
            if !all {
                continue;
            }
            np[x] = y;
            let mx = members.remove(&x).unwrap_or_default();
            members.entry(y).or_default().extend(mx);
            // Aufnahmen verbinden
            let mut gs = [0usize; 2];
            for (k, i) in [a, b].into_iter().enumerate() {
                let r = &prows[i];
                gs[k] = *gid.entry(shot_key(&r.folder, &r.stem)).or_insert_with(|| {
                    gkey.push((r.folder.clone(), r.stem.clone()));
                    parent.push(parent.len());
                    parent.len() - 1
                });
            }
            let (x, y) = (root(&mut parent, gs[0]), root(&mut parent, gs[1]));
            if x != y {
                parent[x] = y;
            }
        }
        for i in 0..prows.len() {
            if let Some(&x) = nid.get(&node(i)) {
                let r = root(&mut np, x);
                // Knoten ohne bestätigten Partner bleiben, wie sie sind
                if members.get(&r).is_none_or(|m| m.len() < 2) {
                    continue;
                }
                let id = *blake3::hash(format!("aehnlich{r}").as_bytes()).as_bytes();
                let p = prows[i].path.to_string_lossy().to_lowercase();
                similar_exact.insert(p.clone(), exact.get(&p).copied());
                file_hash.insert(p, id);
            }
        }
    }
    let mut sets: HashMap<usize, Vec<usize>> = HashMap::new();
    for g in 0..gkey.len() {
        let r = root(&mut parent, g);
        sets.entry(r).or_default().push(g);
    }

    let ignored: HashSet<String> = {
        let mut st = conn.prepare("SELECT key FROM dup_ignored")?;
        let v = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
        v
    };

    let prefs = preferred(lib)?;
    lap("gruppen", &mut t);
    // 6. Aufnahmen beschreiben und Vorschlag bilden
    let (mut dims_groups, mut dims_time) = (0usize, 0f32);
    let mut out = Vec::new();
    for members in sets.into_values() {
        if members.len() < 2 {
            continue;
        }
        let mut copies = Vec::new();
        for g in members {
            let (folder, stem) = &gkey[g];
            copies.push(describe(conn, folder, stem, &file_hash)?);
        }
        let mut grp = DupGroup { copies, ..Default::default() };
        if ignored.contains(&grp.key()) {
            continue;
        }
        for c in &grp.copies {
            for f in &c.files {
                if let Some(e) = similar_exact.get(&f.0.to_string_lossy().to_lowercase()) {
                    grp.similar.insert(f.0.clone(), *e);
                }
            }
        }
        // Pixelmaße nur lesen, wenn sich die Bilddateien der Kopien unterscheiden – byte-gleiche
        // JPGs sind gleich groß (spart bei großen Libraries zehntausende Dateizugriffe)
        if !same_images(&grp.copies) || grp.is_similar() {
            let td = std::time::Instant::now();
            dims_groups += 1;
            for c in &mut grp.copies {
                // Pixelmaße aus dem Zwischenspeicher der Fingerabdrücke, sonst aus dem Dateikopf
                let cached: Vec<Option<(u32, u32)>> =
                    c.files.iter().filter(|f| is_image(&f.0)).map(|f| dims_cache.get(&f.0.to_string_lossy().to_lowercase()).copied()).collect();
                c.dims = if !cached.is_empty() && cached.iter().all(|d| d.is_some()) {
                    cached.into_iter().flatten().max_by_key(|(w, h)| *w as u64 * *h as u64)
                } else {
                    image_dims(&c.files)
                };
            }
            dims_time += td.elapsed().as_secs_f32();
        }
        suggest(&mut grp, &prefs);
        out.push(grp);
    }
    out.sort_by(|a, b| b.savable_bytes().cmp(&a.savable_bytes()).then_with(|| a.copies[a.keep].folder.cmp(&b.copies[b.keep].folder)));
    lap("beschreiben", &mut t);
    let parts: Vec<String> = times.iter().map(|(n, s)| format!("{n} {s:.1} s")).collect();
    log::info!(
        "Duplikatsuche: {} Kandidaten, {} Gruppen in {:.1} s ({}; Pixelmaße für {dims_groups} Gruppen {dims_time:.1} s)",
        n_cand,
        out.len(),
        t0.elapsed().as_secs_f32(),
        parts.join(", ")
    );
    Ok(out)
}

/// Stand der Vorberechnung im Hintergrund.
#[derive(Debug, Clone, Copy, Default)]
pub struct Prepared {
    /// Dateien, die eine Prüfsumme brauchen (gleiche Größe wie eine andere)
    pub total: usize,
    /// davon fertig
    pub ready: usize,
}

struct Candidate {
    path: PathBuf,
    size: u64,
    mtime: i64,
    head: Option<[u8; 32]>,
    full: Option<[u8; 32]>,
}

fn candidates(conn: &Connection) -> Result<Vec<Candidate>> {
    let mut st = conn.prepare(
        "SELECT f.path, f.size, f.mtime, h.size, h.mtime, h.head, h.full FROM files f
         LEFT JOIN file_hashes h ON h.path = f.path
         WHERE f.kind != 'other' AND f.size > 0
           AND f.size IN (SELECT size FROM files WHERE kind != 'other' AND size > 0 GROUP BY size HAVING COUNT(*) > 1)
         ORDER BY f.path",
    )?;
    let rows = st.query_map([], |r| {
        let size = r.get::<_, i64>(1)? as u64;
        let mtime: i64 = r.get(2)?;
        let fresh = r.get::<_, Option<i64>>(3)? == Some(size as i64) && r.get::<_, Option<i64>>(4)? == Some(mtime);
        Ok(Candidate {
            path: PathBuf::from(r.get::<_, String>(0)?),
            size,
            mtime,
            head: if fresh { blob32(r.get(5)?) } else { None },
            full: if fresh { blob32(r.get(6)?) } else { None },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Dateien, deren ganze Prüfsumme gebraucht wird: gleiche Größe und gleicher Anfang wie
/// eine andere Datei.
fn need_full(c: &[Candidate]) -> Vec<usize> {
    let mut by_head: HashMap<(u64, [u8; 32]), Vec<usize>> = HashMap::new();
    for (i, x) in c.iter().enumerate() {
        if let Some(h) = x.head {
            by_head.entry((x.size, h)).or_default().push(i);
        }
    }
    let mut v: Vec<usize> = by_head.into_values().filter(|v| v.len() > 1).flatten().collect();
    v.sort();
    v
}

/// Wie weit sind Prüfsummen und Bild-Fingerabdrücke vorbereitet?
pub fn prepared(lib: &Library) -> Result<Prepared> {
    ensure_tables(&lib.conn)?;
    let c = candidates(&lib.conn)?;
    let full: HashSet<usize> = need_full(&c).into_iter().collect();
    let ready = c.iter().enumerate().filter(|(i, x)| x.head.is_some() && (!full.contains(i) || x.full.is_some())).count();
    let p = print_candidates(&lib.conn)?;
    let p_ready = p.iter().filter(|r| r.print.is_some()).count();
    Ok(Prepared { total: c.len() + p.len(), ready: ready + p_ready })
}

/// Ein Schritt der Vorberechnung im Hintergrund (ein Thread, der Aufrufer setzt die
/// Priorität): bis zu `budget` Dateien hashen und zwischenspeichern – zuerst die Anfänge,
/// dann ganze Dateien mit gleichem Anfang. `failed`: nicht lesbare Dateien (werden in
/// diesem Prozess nicht erneut versucht). Gibt die Zahl der bearbeiteten Dateien zurück;
/// 0 = alles erledigt.
pub fn hash_step(lib: &Library, budget: usize, failed: &mut HashSet<PathBuf>, cancel: &AtomicBool) -> Result<usize> {
    ensure_tables(&lib.conn)?;
    let mut c = candidates(&lib.conn)?;
    let mut done = Vec::new();
    for i in 0..c.len() {
        if done.len() >= budget || cancel.load(Ordering::Relaxed) {
            break;
        }
        if c[i].head.is_none() && !failed.contains(&c[i].path) {
            match hash_head(&c[i].path) {
                Some(h) => {
                    c[i].head = Some(h);
                    done.push(i);
                }
                None => {
                    failed.insert(c[i].path.clone());
                }
            }
        }
    }
    if done.is_empty() {
        for i in need_full(&c) {
            if done.len() >= budget || cancel.load(Ordering::Relaxed) {
                break;
            }
            if c[i].full.is_none() && !failed.contains(&c[i].path) {
                match hash_full(&c[i].path) {
                    Some(f) => {
                        c[i].full = Some(f);
                        done.push(i);
                    }
                    None => {
                        failed.insert(c[i].path.clone());
                    }
                }
            }
        }
    }
    if done.is_empty() {
        // zuletzt die Fingerabdrücke des Bildinhalts (Dekodieren ist teurer: kleineres Budget)
        let rows = print_candidates(&lib.conn)?;
        let mut out = Vec::new();
        for r in &rows {
            if r.print.is_some() || failed.contains(&r.path) {
                continue;
            }
            if out.len() >= (budget / 4).max(1) || cancel.load(Ordering::Relaxed) {
                break;
            }
            match print_file(&r.path) {
                Some(p) => out.push((r, p)),
                None => {
                    failed.insert(r.path.clone());
                }
            }
        }
        store_prints(&lib.conn, &out)?;
        return Ok(out.len());
    }
    let tx = lib.conn.unchecked_transaction()?;
    {
        let mut st = tx.prepare(
            "INSERT INTO file_hashes (path, size, mtime, head, full) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, head = excluded.head, full = excluded.full,
               sample = CASE WHEN file_hashes.size = excluded.size AND file_hashes.mtime = excluded.mtime THEN file_hashes.sample END",
        )?;
        for &i in &done {
            let x = &c[i];
            // Datei während des Lesens geändert? Dann nicht speichern (nächster Durchlauf)
            if mtime_of(&x.path) != Some((x.size, x.mtime)) {
                continue;
            }
            st.execute(params![x.path.to_string_lossy(), x.size as i64, x.mtime, x.head.map(|h| h.to_vec()), x.full.map(|f| f.to_vec())])?;
        }
    }
    tx.commit()?;
    Ok(done.len())
}

/// Sperre, damit fotoSync und fotoLib nicht gleichzeitig vorrechnen. Solange der
/// Rückgabewert lebt, gehört die Vorberechnung diesem Prozess.
pub fn try_lock_background() -> Option<std::fs::File> {
    crate::os::try_lock_file("dups-hash.lock")
}

/// Vorberechnung im Hintergrund: läuft, bis `cancel` gesetzt wird. `pause()` = gerade nicht
/// rechnen (z. B. während eines Syncs). `step` führt einen Schritt aus (z. B. auf einem Thread
/// mit Hintergrund-Priorität) und gibt die Zahl der bearbeiteten Dateien zurück.
pub fn background_loop(cancel: &AtomicBool, pause: impl Fn() -> bool, mut step: impl FnMut(&Library, &mut HashSet<PathBuf>) -> Result<usize>) {
    let mut failed = HashSet::new();
    let mut lib: Option<Library> = None;
    let mut total = 0usize;
    let mut started = std::time::Instant::now();
    while !cancel.load(Ordering::Relaxed) {
        let mut wait = std::time::Duration::from_secs(60);
        if !pause()
            && !FINDING.load(Ordering::SeqCst)
            && let Some(_lock) = try_lock_background()
        {
            if lib.is_none() {
                lib = Library::open_default().map_err(|e| log::warn!("Duplikat-Vorberechnung: Library: {e:#}")).ok();
            }
            if let Some(l) = &lib {
                match step(l, &mut failed) {
                    Ok(0) => {
                        if total > 0 {
                            log::info!("Duplikat-Prüfsummen: {total} Dateien in {:.0} s vorberechnet", started.elapsed().as_secs_f32());
                            total = 0;
                        }
                    }
                    Ok(n) => {
                        if total == 0 {
                            started = std::time::Instant::now();
                        }
                        total += n;
                        wait = std::time::Duration::from_millis(200);
                    }
                    Err(e) => log::warn!("Duplikat-Vorberechnung: {e:#}"),
                }
            }
        }
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until && !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(200).min(wait));
        }
    }
}

fn describe(conn: &Connection, folder: &Path, stem: &str, hashes: &HashMap<String, [u8; 32]>) -> Result<Copy> {
    let f = folder.to_string_lossy();
    let mut st = conn.prepare_cached("SELECT path, size, taken FROM files WHERE folder = ?1 AND stem = ?2 AND kind != 'other' ORDER BY path")?;
    let mut files = Vec::new();
    let mut taken = None;
    for row in st.query_map(params![f, stem], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))? {
        let (p, s, t) = row?;
        let h = hashes.get(&p.to_lowercase()).copied();
        files.push((PathBuf::from(p), s as u64, h));
        if taken.is_none() {
            taken = t;
        }
    }
    let (rating, pick) = conn
        .prepare_cached("SELECT rating, pick FROM labels WHERE folder = ?1 AND stem = ?2")?
        .query_row(params![f, stem], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .optional()?
        .unwrap_or((0, 0));
    let persons: Vec<String> = {
        let mut st = conn.prepare_cached(
            "SELECT DISTINCT p.name FROM faces fa JOIN persons p ON p.id = fa.person_id WHERE fa.folder = ?1 AND fa.stem = ?2 AND fa.state = 'confirmed' ORDER BY p.name",
        )?;
        let v = st.query_map(params![f, stem], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    let keywords: i64 = conn.prepare_cached("SELECT COUNT(*) FROM keywords WHERE folder = ?1 AND stem = ?2")?.query_row(params![f, stem], |r| r.get(0))?;
    let albums: Vec<String> = {
        let mut st = conn.prepare_cached("SELECT a.name FROM album_items i JOIN albums a ON a.id = i.album_id WHERE i.folder = ?1 AND i.stem = ?2 ORDER BY a.name")?;
        let v = st.query_map(params![f, stem], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    Ok(Copy {
        folder: folder.to_path_buf(),
        stem: stem.to_string(),
        files,
        taken,
        rating: rating.clamp(0, 5) as u8,
        pick,
        persons,
        keywords: keywords as usize,
        albums,
        covered: false,
        dims: None,
    })
}

/// Haben alle Kopien dieselben JPG/PNG-Dateien (gleiche Prüfsummen)? Dann sind auch die
/// Pixelmaße gleich und müssen nicht gelesen werden.
fn same_images(copies: &[Copy]) -> bool {
    let set = |c: &Copy| -> Option<Vec<[u8; 32]>> {
        let mut v = Vec::new();
        for f in c.files.iter().filter(|f| is_image(&f.0)) {
            v.push(f.2?);
        }
        v.sort();
        Some(v)
    };
    let first = copies.first().and_then(set);
    first.is_some() && copies.iter().all(|c| set(c) == first)
}

fn is_image(p: &Path) -> bool {
    p.extension().is_some_and(|e| matches!(e.to_string_lossy().to_lowercase().as_str(), "jpg" | "jpeg" | "png"))
}

/// Größte Bildgröße unter den JPG/PNG-Dateien (nur der Dateikopf wird gelesen).
fn image_dims(files: &[(PathBuf, u64, Option<[u8; 32]>)]) -> Option<(u32, u32)> {
    files
        .iter()
        .filter(|f| is_image(&f.0))
        .filter_map(|f| crate::similar::dimensions(&f.0))
        .max_by_key(|(w, h)| *w as u64 * *h as u64)
}

/// Ist `event` derselbe Ordner wie `plain`, nur mit Ereignis dahinter? Gleicher Überordner,
/// Name = Name von `plain` + `_` + Ereignis (`…\07\20160701_Geburt` zu `…\07\20160701`).
fn is_event_variant(event: &Path, plain: &Path) -> bool {
    let low = |p: Option<&Path>| p.map(|p| p.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string());
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let (e, p) = (name(event), name(plain));
    !p.is_empty() && low(event.parent()) == low(plain.parent()) && e.len() > p.len() + 1 && e.starts_with(&p) && e.as_bytes()[p.len()] == b'_'
}

fn is_ancestor(a: &Path, b: &Path) -> bool {
    let (a, b) = (a.to_string_lossy().to_lowercase().replace('/', "\\"), b.to_string_lossy().to_lowercase().replace('/', "\\"));
    let a = a.trim_end_matches('\\');
    b.len() > a.len() && b.starts_with(a) && b.as_bytes()[a.len()] == b'\\'
}

fn scheme_stem(stem: &str) -> bool {
    let b = stem.as_bytes();
    b.len() > 16 && b[..8].iter().all(u8::is_ascii_digit) && b[8] == b'_' && b[9..15].iter().all(u8::is_ascii_digit) && b[15] == b'_'
}

/// Datum `yyyymmdd` im Ordnernamen (oder einem Elternordner) passt zum Aufnahmedatum?
fn folder_matches_date(folder: &Path, taken: Option<&str>) -> bool {
    let Some(t) = taken else { return false };
    let d: String = t.chars().filter(|c| c.is_ascii_digit()).take(8).collect();
    if d.len() < 8 {
        return false;
    }
    folder.ancestors().take(3).any(|a| a.file_name().is_some_and(|n| n.to_string_lossy().contains(&d)))
}

/// Bevorzugte Ordner, wichtigster zuerst.
pub fn preferred(lib: &Library) -> Result<Vec<PathBuf>> {
    ensure_tables(&lib.conn)?;
    let mut st = lib.conn.prepare("SELECT folder FROM dup_preferred ORDER BY prio")?;
    let v = st.query_map([], |r| r.get::<_, String>(0))?.map(|r| r.map(PathBuf::from)).collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

/// Bevorzugte Ordner speichern (Reihenfolge = Rang).
pub fn set_preferred(lib: &Library, folders: &[PathBuf]) -> Result<()> {
    ensure_tables(&lib.conn)?;
    let tx = lib.conn.unchecked_transaction()?;
    tx.execute("DELETE FROM dup_preferred", [])?;
    for (i, f) in folders.iter().enumerate() {
        tx.execute("INSERT OR IGNORE INTO dup_preferred (folder, prio) VALUES (?1, ?2)", params![f.to_string_lossy(), i as i64])?;
    }
    tx.commit()?;
    Ok(())
}

/// Rang des bevorzugten Ordners, in dem `folder` liegt (0 = wichtigster).
pub fn preferred_rank(prefs: &[PathBuf], folder: &Path) -> Option<usize> {
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string();
    let f = norm(folder);
    prefs.iter().position(|p| norm(p) == f || is_ancestor(p, folder))
}

/// Wählt die zu behaltende Aufnahme und begründet die Wahl. Rangfolge: höhere Auflösung
/// (nur wenn alle Kopien eine bekannte Größe haben) → liegt in einem bevorzugten Ordner →
/// deckt die anderen ab (nichts geht verloren) → übrige Merkmale. Gelöscht wird trotzdem nur,
/// was byte-gleich in der behaltenen liegt; eine kleinere Fassung bleibt also erhalten.
pub fn suggest(g: &mut DupGroup, prefs: &[PathBuf]) {
    let n = g.copies.len();
    let hashes: Vec<HashSet<[u8; 32]>> = g.copies.iter().map(|c| c.hashes()).collect();
    let pref_score = |c: &Copy| preferred_rank(prefs, &c.folder).map_or(0, |r| (prefs.len() - r) as i64);
    // Auflösung zählt nur, wenn alle Größen bekannt sind (ein RAF allein hat keine)
    let all_dims = g.copies.iter().all(|c| c.dims.is_some());
    let res_score = |c: &Copy| if all_dims { c.pixels() as i64 } else { 0 };
    // Ordner mit Ereignis schlägt den gleichnamigen ohne (`20160701_Geburt` vor `20160701`)
    let event_score = |c: &Copy| g.copies.iter().filter(|o| is_event_variant(&c.folder, &o.folder)).count() as i64;
    let mut best = ((i64::MIN, i64::MIN, i64::MIN, i64::MIN, i64::MIN), 0usize);
    for i in 0..n {
        let c = &g.copies[i];
        let mut s: i64 = 0;
        // deckt die anderen ab (alle ihre Dateien sind hier vorhanden)
        let covers = (0..n).filter(|&j| j != i && g.copies[j].files.iter().all(|f| f.2.is_some_and(|h| hashes[i].contains(&h)))).count() as i64;
        s += c.files.len() as i64 * 1_000;
        // Original statt Kopie in einem Unterordner
        if (0..n).any(|j| j != i && is_ancestor(&g.copies[j].folder, &c.folder)) {
            s -= 500;
        }
        if scheme_stem(&c.stem) {
            s += 200;
        }
        if folder_matches_date(&c.folder, c.taken.as_deref()) {
            s += 100;
        }
        s += c.persons.len() as i64 * 20 + c.albums.len() as i64 * 10 + c.keywords as i64 * 5 + c.rating as i64 * 3 + (c.pick == 3) as i64 * 5;
        let score = (res_score(c), event_score(c), pref_score(c), covers, s);
        if score > best.0 {
            best = (score, i);
        }
    }
    g.set_keep(best.1);
    g.manual = false;
    let k = best.1;
    let kc = &g.copies[k];
    let mut r = Vec::new();
    if let Some((w, h)) = kc.dims
        && let Some(o) = g.copies.iter().filter(|c| res_score(c) < res_score(kc)).filter_map(|c| c.dims).max_by_key(|(w, h)| *w as u64 * *h as u64)
    {
        r.push(tr!("höhere Auflösung ({w}×{h} statt {ow}×{oh})", w, h, ow = o.0, oh = o.1));
    }
    if let Some(o) = g.copies.iter().find(|o| is_event_variant(&kc.folder, &o.folder)) {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        r.push(tr!("Ordner mit Ereignis ({this} statt {other})", this = name(&kc.folder), other = name(&o.folder)));
    }
    let kp = pref_score(kc);
    if kp > 0 && g.copies.iter().any(|c| pref_score(c) < kp) {
        let p = &prefs[prefs.len() - kp as usize];
        r.push(tr!("liegt im bevorzugten Ordner {folder}", folder = p.display()));
    }
    if !g.transfers.is_empty() {
        let mut e: Vec<String> = g.transfers.iter().map(|t| crate::group::ext_label(&t.0)).collect();
        e.sort();
        e.dedup();
        r.push(tr!("übernimmt {formats} aus einer Kopie", formats = e.join(" + ")));
    }
    let others_covered = g.copies.iter().enumerate().filter(|(i, _)| *i != k).all(|(_, c)| c.covered);
    if others_covered && g.transfers.is_empty() && kc.files.len() > g.copies.iter().enumerate().filter(|(i, _)| *i != k).map(|(_, c)| c.files.len()).min().unwrap_or(0) {
        r.push(tr!("enthält alle Formate ({formats})", formats = kc.formats()));
    }
    if g.copies.iter().enumerate().any(|(i, c)| i != k && is_ancestor(&kc.folder, &c.folder)) {
        r.push(tr!("Original – die anderen liegen in einem Unterordner").into());
    }
    if scheme_stem(&kc.stem) && g.copies.iter().any(|c| !scheme_stem(&c.stem)) {
        r.push(tr!("Dateiname nach dem Namensschema").into());
    }
    if folder_matches_date(&kc.folder, kc.taken.as_deref()) && g.copies.iter().any(|c| !folder_matches_date(&c.folder, c.taken.as_deref())) {
        r.push(tr!("Ordnerdatum passt zum Aufnahmedatum").into());
    }
    if kc.has_metadata() && g.copies.iter().enumerate().any(|(i, c)| i != k && !c.has_metadata()) {
        r.push(tr!("hat Bewertung, Personen, Stichwörter oder Alben").into());
    }
    if r.is_empty() {
        r.push(tr!("gleichwertig – erste Aufnahme").into());
    }
    let partial: Vec<&Copy> = g.copies.iter().enumerate().filter(|(i, c)| *i != k && !c.covered).map(|(_, c)| c).collect();
    if !partial.is_empty() {
        r.push(crate::trn!(partial.len(), "{n} Aufnahme mit weiteren Dateien bleibt erhalten", "{n} Aufnahmen mit weiteren Dateien bleiben erhalten"));
    }
    g.reasons = r;
}

/// Fehlende Formate zur behaltenen Aufnahme verschieben (vor dem Löschen der Kopien).
/// Gibt Fehler als Text zurück; eine nicht verschobene Datei bleibt, wo sie ist.
pub fn apply_transfers(lib: &Library, g: &DupGroup) -> Vec<String> {
    let mut errors = Vec::new();
    for (src, dest) in &g.transfers {
        if !src.exists() {
            continue;
        }
        match crate::resort::move_file_safe(src, dest) {
            Ok(()) => {
                if let Err(e) = lib.move_file(src, dest) {
                    errors.push(format!("Library {}: {e:#}", dest.display()));
                }
                log::info!("Duplikate: ergänzt {} → {}", src.display(), dest.display());
            }
            Err(e) => errors.push(format!("{} → {}: {e:#}", src.display(), dest.display())),
        }
    }
    errors
}

/// Bessere Fassung übernehmen: Die Dateien der Kopie `from` ersetzen die schlechteren der
/// Kopie `to` (geringere Auflösung oder bei gleicher Auflösung kleinere Datei) und bekommen
/// deren Namen; `to` behält Ordner, Name und XMP. Danach bleibt von `from` nichts übrig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrade {
    pub from: usize,
    pub to: usize,
    /// (bessere Datei bei `from`, schlechtere bei `to`): die schlechtere kommt in den
    /// Papierkorb, die bessere an ihren Platz
    pub replace: Vec<(PathBuf, PathBuf)>,
    /// Formate, die `to` fehlen: (Quelle, Ziel unter dem Namen von `to`)
    pub add: Vec<(PathBuf, PathBuf)>,
    /// Dateien von `from`, die byte-gleich schon bei `to` liegen (werden gelöscht)
    pub drop: Vec<PathBuf>,
}

impl Upgrade {
    /// Dateien, die gelöscht werden: die schlechteren und die doppelten
    pub fn removed(&self) -> Vec<PathBuf> {
        self.replace.iter().map(|r| r.1.clone()).chain(self.drop.iter().cloned()).collect()
    }
}

/// Endung zum Vergleichen (`jpeg` = `jpg`, `heic` = `hif`).
fn norm_ext(p: &Path) -> String {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match e.as_str() {
        "jpeg" => "jpg".into(),
        "heic" | "heif" => "hif".into(),
        "tiff" => "tif".into(),
        _ => e,
    }
}

/// Plan, um `to` durch die bessere Fassung aus `from` zu ersetzen – nur wenn `from` wirklich
/// besser ist und jede ihrer Dateien unterkommt. RAW-Dateien werden nie ersetzt (verschiedene
/// RAWs sind verschiedene Aufnahmen), nur ergänzt oder als byte-gleich verworfen.
pub fn upgrade_plan(g: &DupGroup, from: usize, to: usize) -> Option<Upgrade> {
    if from == to || from >= g.copies.len() || to >= g.copies.len() {
        return None;
    }
    let (f, t) = (&g.copies[from], &g.copies[to]);
    let mut up = Upgrade { from, to, replace: Vec::new(), add: Vec::new(), drop: Vec::new() };
    let mut better = false;
    // echte Prüfsumme (bei Bildern, die nur über den Inhalt dazugehören, steht in `files`
    // eine gemeinsame Ersatz-Prüfsumme)
    let real = |p: &Path, h: &Option<[u8; 32]>| g.similar.get(p).copied().unwrap_or(*h);
    for (p, size, h) in &f.files {
        let e = norm_ext(p);
        match t.files.iter().find(|(tp, _, _)| norm_ext(tp) == e) {
            Some((tp, _, th)) if real(p, h).is_some() && real(p, h) == real(tp, th) => up.drop.push(p.clone()),
            Some((tp, tsize, _)) => {
                // nur Bilder, die über den Bildinhalt zusammengehören
                if !is_image(p) || !g.similar.contains_key(p) || !g.similar.contains_key(tp) {
                    return None;
                }
                // höhere Auflösung oder gleich groß, aber größere Datei (bessere Qualität);
                // ist nur eine Auflösung bekannt, lässt sich nichts sagen
                let (fp, tpx) = (f.pixels(), t.pixels());
                let ahead = match (fp, tpx) {
                    (0, 0) => size > tsize,
                    (0, _) | (_, 0) => false,
                    _ => fp > tpx || (fp == tpx && size > tsize),
                };
                if !ahead {
                    return None;
                }
                better = true;
                up.replace.push((p.clone(), tp.clone()));
            }
            None => {
                let name = format!("{}.{}", t.stem, p.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_default());
                let dest = t.folder.join(name);
                if dest.exists() {
                    return None;
                }
                up.add.push((p.clone(), dest));
            }
        }
    }
    better.then_some(up)
}

/// Beste Fassung für `to` aus den anderen Kopien der Gruppe (höchste Auflösung, dann größte
/// Datei), falls es eine bessere gibt.
pub fn upgrade_for(g: &DupGroup, to: usize) -> Option<Upgrade> {
    (0..g.copies.len())
        .filter_map(|i| upgrade_plan(g, i, to))
        .max_by_key(|u| (g.copies[u.from].pixels(), g.copies[u.from].bytes()))
}

/// Bessere Fassung übernehmen (nach Rückfrage, vor dem Löschen der übrigen Dateien von
/// `from`). Prüft erneut, dass die Bilder dasselbe zeigen, entfernt die schlechteren Dateien
/// mit `remove` (Papierkorb), verschiebt die besseren an ihren Platz, überträgt Alben und gibt
/// (frei gewordene Bytes, neue Bewertung falls geändert) zurück – die Sidecar schreibt der
/// Aufrufer. Bei einem Fehler vor dem Entfernen ändert sich nichts; scheitert danach ein
/// Verschieben, liegt die schlechtere Datei im Papierkorb und die bessere noch bei `from`.
pub fn apply_upgrade(
    lib: &Library,
    g: &DupGroup,
    up: &Upgrade,
    remove: &mut dyn FnMut(&[PathBuf]) -> Vec<(PathBuf, String)>,
) -> Result<(u64, Option<(u8, i64)>)> {
    let conn = &lib.conn;
    for (src, dest) in &up.replace {
        anyhow::ensure!(src.is_file() && dest.is_file(), "{} oder {} fehlt – bitte neu suchen", src.display(), dest.display());
        let same = matches!((print_cached(conn, src), print_cached(conn, dest)), (Some(a), Some(b)) if a.same_image(&b))
            && crate::similar::fine_distance(src, dest).is_some_and(|f| crate::similar::confirmed(f, src.parent() == dest.parent()));
        anyhow::ensure!(same, "{} zeigt nicht mehr dasselbe Bild – bitte neu suchen", dest.display());
    }
    for (src, dest) in &up.add {
        anyhow::ensure!(src.is_file() && !dest.exists(), "{} fehlt oder {} ist schon belegt – bitte neu suchen", src.display(), dest.display());
    }
    for p in &up.drop {
        let to = &g.copies[up.to];
        let h = full_hash_cached(conn, p);
        anyhow::ensure!(
            h.is_some() && to.files.iter().any(|(tp, _, _)| full_hash_cached(conn, tp) == h),
            "{} ist nicht mehr byte-gleich – bitte neu suchen",
            p.display()
        );
    }
    let worse: Vec<PathBuf> = up.replace.iter().map(|r| r.1.clone()).collect();
    let freed: u64 = worse.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    let failed = remove(&worse);
    if let Some((p, e)) = failed.first() {
        anyhow::bail!("{} ließ sich nicht entfernen: {e}", p.display());
    }
    // Einträge der schlechteren Dateien weg, damit die besseren ihren Pfad übernehmen können
    // (Gesichter hängen an der Aufnahme und bleiben – sie liegen im selben Bild)
    for p in &worse {
        let s = p.to_string_lossy();
        for table in ["files", "analysis", "file_hashes", "image_prints", "face_scans"] {
            conn.execute(&format!("DELETE FROM {table} WHERE path = ?1"), [&s]).ok();
        }
        // Vorschauen der schlechteren Fassung verwerfen (der Cache hängt am Pfad)
        let (t, sc) = crate::preview::preview_paths(p);
        let _ = std::fs::remove_file(t);
        let _ = std::fs::remove_file(sc);
    }
    for (src, dest) in up.replace.iter().chain(&up.add) {
        crate::resort::move_file_safe(src, dest).with_context(|| format!("{} → {}", src.display(), dest.display()))?;
        lib.move_file(src, dest)?;
        crate::preview::move_cached(src, dest);
        log::info!("Duplikate: bessere Fassung {} → {}", src.display(), dest.display());
    }
    // Bewertung und Alben übernehmen
    let (f, t) = (&g.copies[up.from], &g.copies[up.to]);
    conn.execute(
        "INSERT OR IGNORE INTO album_items (album_id, folder, stem, added)
         SELECT album_id, ?3, ?4, added FROM album_items WHERE folder = ?1 AND stem = ?2",
        params![f.folder.to_string_lossy(), f.stem, t.folder.to_string_lossy(), t.stem],
    )?;
    let rating = t.rating.max(f.rating);
    let pick = if f.pick == 3 || (t.pick == 0 && f.pick != 0) { f.pick } else { t.pick };
    Ok((freed, ((rating, pick) != (t.rating, t.pick)).then_some((rating, pick))))
}

/// Gruppe künftig nicht mehr anzeigen.
pub fn ignore(lib: &Library, g: &DupGroup) -> Result<()> {
    ensure_tables(&lib.conn)?;
    lib.conn.execute(
        "INSERT OR REPLACE INTO dup_ignored (key, added) VALUES (?1, ?2)",
        params![g.key(), chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()],
    )?;
    Ok(())
}

/// Bewertung und Alben der zu löschenden Kopien auf die behaltene Aufnahme übertragen.
/// Gibt die neue Bewertung zurück, wenn sie sich ändert (die Sidecar schreibt der Aufrufer).
pub fn merge_into_keep(lib: &Library, g: &DupGroup) -> Result<Option<(u8, i64)>> {
    let k = &g.copies[g.keep];
    let kf = k.folder.to_string_lossy().to_string();
    let mut rating = k.rating;
    let mut pick = k.pick;
    for (_, c) in g.removable() {
        rating = rating.max(c.rating);
        if c.pick == 3 || (pick == 0 && c.pick != 0) {
            pick = c.pick;
        }
        lib.conn.execute(
            "INSERT OR IGNORE INTO album_items (album_id, folder, stem, added)
             SELECT album_id, ?3, ?4, added FROM album_items WHERE folder = ?1 AND stem = ?2",
            params![c.folder.to_string_lossy(), c.stem, kf, k.stem],
        )?;
    }
    Ok(((rating, pick) != (k.rating, k.pick)).then_some((rating, pick)))
}

/// Begleitdateien (XMP, ON1 …) einer Aufnahme
pub fn sidecars(c: &Copy) -> Vec<PathBuf> {
    let media: Vec<PathBuf> = c.files.iter().map(|f| f.0.clone()).collect();
    crate::resort::sidecars_of(&c.folder, &c.stem, &media)
}

/// Schnelle Prüfung vor dem Löschen: Die Dateien der Kopie und ihre Gegenstücke in der
/// behaltenen Aufnahme gibt es noch, unverändert (Größe + Änderungszeit wie beim Hashen).
pub fn still_covered(conn: &Connection, g: &DupGroup, i: usize) -> bool {
    let c = &g.copies[i];
    let k = &g.copies[g.keep];
    let unchanged = |p: &Path, size: u64| -> bool {
        let Some((s, m)) = mtime_of(p) else { return false };
        let row = |table: &str| {
            conn.query_row(&format!("SELECT size, mtime FROM {table} WHERE path = ?1"), [p.to_string_lossy()], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)?)))
                .ok()
        };
        s == size && (row("file_hashes") == Some((s, m)) || (g.similar.contains_key(p) && row("image_prints") == Some((s, m))))
    };
    c.covered
        && c.files.iter().all(|(p, size, h)| {
            if let Some((_, dest)) = g.transfers.iter().find(|t| &t.0 == p) {
                // wandert zur behaltenen Aufnahme: muss noch da sein, das Ziel frei
                return p.is_file() && !dest.exists();
            }
            h.is_some_and(|h| k.files.iter().any(|(kp, ks, kh)| *kh == Some(h) && unchanged(kp, *ks))) && unchanged(p, *size)
        })
}

/// Ganze Prüfsumme einer Datei: aus dem Zwischenspeicher, wenn die Datei unverändert ist,
/// sonst neu gelesen und gespeichert.
fn full_hash_cached(conn: &Connection, p: &Path) -> Option<[u8; 32]> {
    let (size, mtime) = mtime_of(p)?;
    let cached: Option<(i64, i64, Option<Vec<u8>>)> = conn
        .query_row("SELECT size, mtime, full FROM file_hashes WHERE path = ?1", [p.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .ok()
        .flatten();
    if let Some((s, m, f)) = cached
        && s as u64 == size
        && m == mtime
        && let Some(f) = blob32(f)
    {
        return Some(f);
    }
    let f = hash_full(p)?;
    // während des Lesens geändert? Dann nicht merken
    if mtime_of(p) == Some((size, mtime)) {
        let _ = conn.execute(
            "INSERT INTO file_hashes (path, size, mtime, head, full) VALUES (?1, ?2, ?3, NULL, ?4)
             ON CONFLICT(path) DO UPDATE SET full = excluded.full,
               head = CASE WHEN file_hashes.size = excluded.size AND file_hashes.mtime = excluded.mtime THEN file_hashes.head END,
               sample = CASE WHEN file_hashes.size = excluded.size AND file_hashes.mtime = excluded.mtime THEN file_hashes.sample END,
               size = excluded.size, mtime = excluded.mtime",
            params![p.to_string_lossy(), size as i64, mtime, f.to_vec()],
        );
    }
    Some(f)
}

/// Letzte Prüfung direkt vor dem Löschen: Jede Datei der Kopie liegt **byte-gleich** (ganze
/// Prüfsumme) in der behaltenen Aufnahme. Die Suche vergleicht ggf. nur Stichproben – erst
/// diese Prüfung gibt eine Kopie zum Löschen frei. Formate, die zur behaltenen Aufnahme
/// wandern, müssen nur noch vorhanden sein. Schon verschwundene Dateien (z. B. im Explorer
/// verschoben) gelten als erledigt: Löschen entfernt dann nur ihren veralteten Library-Eintrag.
pub fn verify_before_delete(conn: &Connection, g: &DupGroup, i: usize) -> bool {
    let k = &g.copies[g.keep];
    let c = &g.copies[i];
    c.files.iter().all(|(p, size, h)| {
        if file_gone(p) {
            return true;
        }
        if g.transfers.iter().any(|t| &t.0 == p) {
            return p.is_file();
        }
        if let Some(full) = full_hash_cached(conn, p)
            && k.files.iter().filter(|(_, ks, kh)| ks == size && (h.is_none() || kh == h)).any(|(kp, _, _)| full_hash_cached(conn, kp) == Some(full))
        {
            return true;
        }
        // gleiches Bild, andere Datei: Fingerabdrücke beider Dateien frisch vergleichen
        g.similar.contains_key(p)
            && h.is_some()
            && k.files.iter().filter(|(kp, _, kh)| kh == h && g.similar.contains_key(kp)).any(|(kp, _, _)| {
                let same_folder = c.folder.to_string_lossy().eq_ignore_ascii_case(&k.folder.to_string_lossy());
                kp.is_file()
                    && matches!((print_cached(conn, p), print_cached(conn, kp)), (Some(a), Some(b)) if a.same_image(&b))
                    && crate::similar::fine_distance(p, kp).is_some_and(|f| crate::similar::confirmed(f, same_folder))
            })
    })
}

/// Datei nicht mehr da, obwohl ihr Laufwerk erreichbar ist? Ein abgestecktes Laufwerk oder
/// eine getrennte Freigabe zählt nicht als verschwunden.
fn file_gone(p: &Path) -> bool {
    if p.exists() {
        return false;
    }
    let root: PathBuf = p.components().take_while(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir)).collect();
    !root.as_os_str().is_empty() && root.is_dir()
}

/// Eine Kopie wirklich gleich der behaltenen? Liest beide ganz (langsam).
pub fn verify_covered(g: &DupGroup, i: usize) -> bool {
    let k = &g.copies[g.keep];
    let c = &g.copies[i];
    c.files.iter().all(|(p, size, _)| {
        if g.transfers.iter().any(|t| &t.0 == p) {
            return p.is_file();
        }
        let Ok(h) = crate::resort::hash_file(p) else { return false };
        k.files.iter().any(|(kp, ks, _)| ks == size && crate::resort::hash_file(kp).is_ok_and(|kh| kh == h))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib_with(dir: &Path, files: &[(&str, &[u8])]) -> Library {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        for (rel, data) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            let (size, mtime) = mtime_of(&p).unwrap();
            let ext = p.extension().unwrap().to_string_lossy().to_string();
            let kind = if ext.eq_ignore_ascii_case("raf") { "raw" } else { "jpeg" };
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '2025-06-14T10:00:00')",
                    params![
                        p.to_string_lossy(),
                        p.parent().unwrap().to_string_lossy(),
                        p.file_stem().unwrap().to_string_lossy(),
                        ext,
                        kind,
                        size as i64,
                        mtime
                    ],
                )
                .unwrap();
        }
        lib
    }

    #[test]
    fn sample_match_is_rejected_before_delete() {
        let dir = std::env::temp_dir().join(format!("fotodups-sample-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // gleich in Anfang, Mitte und Ende, verschieden dazwischen: die Stichprobe hält die
        // Dateien für gleich, die volle Prüfung vor dem Löschen nicht
        let a = vec![5u8; 1_000_000];
        let mut b = a.clone();
        b[200_000] = 6;
        let lib = lib_with(&dir, &[("x/DSCF9.JPG", &a), ("y/DSCF9.JPG", &b)]);
        let cancel = AtomicBool::new(false);
        let groups = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        let other = (g.keep + 1) % 2;
        assert_eq!(g.removable().count(), 1);
        assert!(!verify_before_delete(&lib.conn, g, other));
        // die volle Prüfsumme ist jetzt gemerkt; Topf ganz bekannt → nächste Suche vergleicht voll
        let again = find(&lib, &cancel, |_| {}).unwrap();
        assert!(again.is_empty(), "{again:#?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vanished_copy_counts_as_removed() {
        let dir = std::env::temp_dir().join(format!("fotodups-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = vec![3u8; 50_000];
        let lib = lib_with(&dir, &[("x_Ereignis/DSCF7.JPG", &a), ("x/DSCF7.JPG", &a)]);
        let cancel = AtomicBool::new(false);
        let groups = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        let (other, c) = g.removable().next().unwrap();
        // Kopie inzwischen weg (im Explorer verschoben): gilt als erledigt
        std::fs::remove_dir_all(&c.folder).unwrap();
        assert!(verify_before_delete(&lib.conn, g, other));
        // Laufwerk nicht erreichbar: nicht als verschwunden werten
        assert!(!file_gone(Path::new(r"\\keinserver-xyz\frei\DSCF7.JPG")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_groups_and_suggests_original() {
        let dir = std::env::temp_dir().join(format!("fotodups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = vec![1u8; 100_000];
        let mut b = vec![1u8; 100_000];
        b[90_000] = 2; // gleicher Kopf, anderes Ende
        let raw = vec![7u8; 5000];
        let lib = lib_with(
            &dir,
            &[
                ("20250614_Ausflug/20250614_100000_DSCF1.JPG", &a),
                ("20250614_Ausflug/20250614_100000_DSCF1.RAF", &raw),
                ("20250614_Ausflug/auswahl/DSCF1.JPG", &a),
                ("20250614_Ausflug/DSCF2.JPG", &b),
                ("other/DSCF2.JPG", &b[..99_999]),
            ],
        );
        let cancel = AtomicBool::new(false);
        let groups = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(groups.len(), 1, "{groups:#?}");
        let g = &groups[0];
        assert_eq!(g.copies.len(), 2);
        let k = &g.copies[g.keep];
        assert_eq!(k.stem, "20250614_100000_DSCF1");
        assert_eq!(g.removable().count(), 1);
        assert!(g.reasons.iter().any(|r| r.contains("Unterordner")), "{:?}", g.reasons);
        // Cache: zweiter Lauf liefert dasselbe
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM file_hashes WHERE sample IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3); // drei gleich große Dateien mit gleichem Anfang: Stichprobe statt ganzer Datei
        let again = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(again.len(), 1);
        assert!(verify_covered(&again[0], (again[0].keep + 1) % 2));
        let other = (again[0].keep + 1) % 2;
        assert!(still_covered(&lib.conn, &again[0], other));
        assert!(verify_before_delete(&lib.conn, &again[0], other));
        // Bewertung und Album der Kopie wandern zur behaltenen Aufnahme
        let oc = &again[0].copies[other];
        lib.conn.execute("INSERT INTO labels (folder, stem, rating, pick) VALUES (?1, ?2, 4, 3)", params![oc.folder.to_string_lossy(), oc.stem]).unwrap();
        lib.conn.execute("INSERT INTO albums (id, name, kind, created) VALUES (1, 'A', 'static', '')", []).unwrap();
        lib.conn.execute("INSERT INTO album_items (album_id, folder, stem, added) VALUES (1, ?1, ?2, '')", params![oc.folder.to_string_lossy(), oc.stem]).unwrap();
        let again = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(merge_into_keep(&lib, &again[0]).unwrap(), Some((4, 3)));
        let k = &again[0].copies[again[0].keep];
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM album_items WHERE folder = ?1 AND stem = ?2", params![k.folder.to_string_lossy(), k.stem], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // Ignorieren
        ignore(&lib, &again[0]).unwrap();
        assert!(find(&lib, &cancel, |_| {}).unwrap().is_empty());
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferred_copy_gets_missing_raw() {
        let dir = std::env::temp_dir().join(format!("fotodups-xfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let jpg = vec![4u8; 80_000];
        let raw = vec![9u8; 90_000];
        let lib = lib_with(&dir, &[("archiv/DSCF7.JPG", &jpg), ("neu/20250101_120000_DSCF7.JPG", &jpg), ("neu/20250101_120000_DSCF7.RAF", &raw)]);
        set_preferred(&lib, &[dir.join("archiv")]).unwrap();
        let cancel = AtomicBool::new(false);
        let g = find(&lib, &cancel, |_| {}).unwrap().remove(0);
        assert_eq!(g.copies[g.keep].folder, dir.join("archiv"));
        assert_eq!(g.removable().count(), 1);
        let other = (g.keep + 1) % 2;
        assert!(still_covered(&lib.conn, &g, other));
        assert!(verify_covered(&g, other));
        assert!(apply_transfers(&lib, &g).is_empty());
        assert!(dir.join("archiv/DSCF7.RAF").is_file());
        assert!(!dir.join("neu/20250101_120000_DSCF7.RAF").exists());
        let n: i64 = lib.conn.query_row("SELECT COUNT(*) FROM files WHERE folder = ?1 AND stem = 'DSCF7'", params![dir.join("archiv").to_string_lossy()], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        // nach dem Verschieben ist die Kopie weiterhin vollständig abgedeckt
        let g = find(&lib, &cancel, |_| {}).unwrap().remove(0);
        assert_eq!(g.copies[g.keep].folder, dir.join("archiv"));
        assert_eq!(g.removable().count(), 1);
        assert!(g.transfers.is_empty());
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn jpeg(shift: u32, quality: u8) -> Vec<u8> {
        let img = image::RgbImage::from_fn(320, 240, |x, y| {
            let v = (((x + shift) * 255 / 320) ^ (y * 200 / 240)) as u8;
            image::Rgb([v, v / 2, 255 - v])
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn resaved_image_is_found_and_verified() {
        let dir = std::env::temp_dir().join(format!("fotodups-sim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b, other) = (jpeg(0, 92), jpeg(0, 60), jpeg(120, 92));
        let (s1, s2) = (jpeg(60, 85), jpeg(60, 70));
        assert_ne!(a.len(), b.len());
        // Serienbild: gleiches JPG-Bild, aber verschiedene RAWs → zwei Aufnahmen, kein Duplikat
        let lib = lib_with(
            &dir,
            &[
                ("orig/A.JPG", &a),
                ("neu/A.JPG", &b),
                ("x/C.JPG", &other),
                ("s1/S.JPG", &s1),
                ("s1/S.RAF", &[1u8; 300]),
                ("s2/S.JPG", &s2),
                ("s2/S.RAF", &[2u8; 301]),
            ],
        );
        let cancel = AtomicBool::new(false);
        let groups = find(&lib, &cancel, |_| {}).unwrap();
        let g = groups.iter().find(|g| g.copies.iter().any(|c| c.folder == dir.join("neu"))).expect("Gruppe fehlt");
        assert!(g.is_similar());
        let folders: Vec<_> = g.copies.iter().map(|c| c.folder.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert!(!folders.contains(&"x".to_string()), "{folders:?}");
        // s1/s2 haben verschiedene RAWs: nicht mit A verbunden und keine eigene Gruppe
        assert!(!folders.iter().any(|f| f.starts_with('s')), "{folders:?}");
        assert!(groups.iter().all(|g| !g.copies.iter().any(|c| c.folder == dir.join("s2"))));
        let other_i = (g.keep + 1) % g.copies.len();
        assert!(g.resaved(other_i));
        assert_eq!(g.removable().count(), g.copies.len() - 1);
        for (i, _) in g.removable() {
            assert!(still_covered(&lib.conn, g, i));
            assert!(verify_before_delete(&lib.conn, g, i));
        }
        // Bild geändert: Prüfung vor dem Löschen schlägt fehl
        let gone = g.copies[other_i].files[0].0.clone();
        std::fs::write(&gone, jpeg(200, 80)).unwrap();
        if other_i != g.keep {
            assert!(!verify_before_delete(&lib.conn, g, other_i));
        }
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn jpeg_sized(w: u32, h: u32, quality: u8) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let v = ((x * 255 / w) ^ (y * 200 / h)) as u8;
            image::Rgb([v, v / 2, 255 - v])
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&img).unwrap();
        out
    }

    #[test]
    fn better_version_replaces_worse_in_place() {
        let dir = std::env::temp_dir().join(format!("fotodups-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (small, big) = (jpeg_sized(320, 240, 75), jpeg_sized(640, 480, 92));
        let lib = lib_with(&dir, &[("20130828_Hamburg/IMG_1.JPG", &small), ("x/DSC9.JPG", &big)]);
        let pref = dir.join("20130828_Hamburg");
        std::fs::write(pref.join("IMG_1.xmp"), b"<x/>").unwrap();
        lib.conn
            .execute("INSERT INTO labels (folder, stem, rating, pick) VALUES (?1, 'DSC9', 4, 3)", [dir.join("x").to_string_lossy()])
            .unwrap();
        let cancel = AtomicBool::new(false);
        let groups = find(&lib, &cancel, |_| {}).unwrap();
        assert_eq!(groups.len(), 1, "{groups:#?}");
        let g = &groups[0];
        let to = g.copies.iter().position(|c| c.folder == pref).unwrap();
        let from = 1 - to;
        // nur in Richtung der besseren Fassung
        assert!(upgrade_for(g, from).is_none());
        let up = upgrade_for(g, to).expect("bessere Fassung");
        assert_eq!(up.from, from);
        assert_eq!(up.replace, vec![(dir.join("x/DSC9.JPG"), pref.join("IMG_1.JPG"))]);
        assert!(up.add.is_empty() && up.drop.is_empty());
        // „Sichere übernehmen“: tauscht nur, wenn die schlechtere im bevorzugten Ordner liegt
        assert_eq!(g.safe_upgrade(&[pref.clone()]), Some(up.clone()));
        assert_eq!(g.safe_upgrade(&[dir.join("x")]), None);
        assert_eq!(g.safe_upgrade(&[]), None);

        let mut removed = Vec::new();
        let mut remove = |files: &[PathBuf]| -> Vec<(PathBuf, String)> {
            for f in files {
                std::fs::remove_file(f).unwrap();
                removed.push(f.clone());
            }
            Vec::new()
        };
        let (freed, rating) = apply_upgrade(&lib, g, &up, &mut remove).unwrap();
        assert_eq!(removed, vec![pref.join("IMG_1.JPG")]);
        assert_eq!(freed, small.len() as u64);
        assert_eq!(rating, Some((4, 3)), "Bewertung der besseren Kopie wird übernommen");
        // bessere Datei liegt unter dem alten Namen, XMP bleibt, Quelle ist weg
        assert_eq!(std::fs::read(pref.join("IMG_1.JPG")).unwrap(), big);
        assert!(pref.join("IMG_1.xmp").is_file());
        assert!(!dir.join("x/DSC9.JPG").exists());
        let (stem, size): (String, i64) = lib
            .conn
            .query_row("SELECT stem, size FROM files WHERE path = ?1", [up.replace[0].1.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((stem.as_str(), size), ("IMG_1", big.len() as i64));
        assert_eq!(lib.conn.query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_step_prepares_hashes() {
        let dir = std::env::temp_dir().join(format!("fotodups-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = vec![3u8; 70_000];
        let lib = lib_with(&dir, &[("x/A.JPG", &a), ("y/A.JPG", &a), ("z/B.JPG", &[5u8; 10])]);
        let cancel = AtomicBool::new(false);
        let mut failed = HashSet::new();
        assert_eq!(prepared(&lib).unwrap().ready, 0);
        // 2 Prüfsummen + 3 Bild-Fingerabdrücke
        assert_eq!(prepared(&lib).unwrap().total, 5);
        assert_eq!(hash_step(&lib, 10, &mut failed, &cancel).unwrap(), 2); // Anfänge
        assert_eq!(hash_step(&lib, 10, &mut failed, &cancel).unwrap(), 2); // ganze Dateien
        assert_eq!(hash_step(&lib, 10, &mut failed, &cancel).unwrap(), 2); // Fingerabdrücke (Budget 10/4)
        assert_eq!(hash_step(&lib, 10, &mut failed, &cancel).unwrap(), 1);
        assert_eq!(hash_step(&lib, 10, &mut failed, &cancel).unwrap(), 0);
        let p = prepared(&lib).unwrap();
        assert_eq!((p.ready, p.total), (5, 5));
        assert_eq!(find(&lib, &cancel, |_| {}).unwrap().len(), 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_copy_is_not_removable() {
        let h = |b: u8| Some([b; 32]);
        let c = |folder: &str, stem: &str, files: Vec<Option<[u8; 32]>>| Copy {
            folder: PathBuf::from(folder),
            stem: stem.into(),
            files: files.into_iter().enumerate().map(|(i, x)| (PathBuf::from(format!("{folder}\\{stem}.{i}")), 10, x)).collect(),
            taken: None,
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims: None,
        };
        // A hat JPG, B hat JPG + RAF → B behalten, A abgedeckt
        let mut g = DupGroup { copies: vec![c(r"D:\x", "A", vec![h(1)]), c(r"D:\y", "B", vec![h(1), h(2)])], keep: 0, reasons: vec![], manual: false, transfers: vec![], ..Default::default() };
        suggest(&mut g, &[]);
        assert_eq!(g.keep, 1);
        assert!(g.copies[0].covered);
        // A behalten: das RAF von B wandert zu A, dann ist B löschbar
        g.set_keep(0);
        assert_eq!(g.removable().count(), 1);
        assert_eq!(g.transfers.len(), 1);
        assert_eq!(g.transfers[0].1, PathBuf::from(r"D:\x\A.1"));
        assert_eq!(g.savable_bytes(), 10);
        // B hat ein anderes JPG (gleiches Format, anderer Inhalt) → nicht löschbar, nichts wandert
        let mut g = DupGroup { copies: vec![c(r"D:\x", "A", vec![h(1)]), c(r"D:\y", "B", vec![h(1), h(3)])], keep: 0, reasons: vec![], manual: false, transfers: vec![], ..Default::default() };
        g.copies[1].files[1].0 = PathBuf::from(r"D:\y\B.0");
        g.set_keep(0);
        assert_eq!(g.removable().count(), 0);
        assert!(g.transfers.is_empty());
    }

    #[test]
    fn preferred_folder_wins_but_never_loses_files() {
        let h = |b: u8| Some([b; 32]);
        let c = |folder: &str, stem: &str, files: Vec<Option<[u8; 32]>>| Copy {
            folder: PathBuf::from(folder),
            stem: stem.into(),
            files: files.into_iter().enumerate().map(|(i, x)| (PathBuf::from(format!("{folder}\\{stem}.{i}")), 10, x)).collect(),
            taken: None,
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims: None,
        };
        // ohne Bevorzugung: Namensschema gewinnt
        let mut g = DupGroup {
            copies: vec![c(r"D:\Fotos\2025\20250614_Ausflug", "20250614_100000_DSCF1", vec![h(1)]), c(r"D:\Archiv\alt", "DSCF1", vec![h(1)])],
            keep: 0,
            reasons: vec![],
            manual: false,
            transfers: vec![],
            ..Default::default()
        };
        suggest(&mut g, &[]);
        assert_eq!(g.keep, 0);
        // Archiv bevorzugt (auch als Elternordner, andere Schreibweise)
        let prefs = vec![PathBuf::from("d:/archiv"), PathBuf::from(r"D:\Fotos")];
        assert_eq!(preferred_rank(&prefs, Path::new(r"D:\Archiv\alt")), Some(0));
        assert_eq!(preferred_rank(&prefs, Path::new(r"D:\Archivalt")), None);
        suggest(&mut g, &prefs);
        assert_eq!(g.keep, 1);
        assert!(g.reasons[0].contains("bevorzugten Ordner"), "{:?}", g.reasons);
        // Reihenfolge entscheidet
        suggest(&mut g, &[PathBuf::from(r"D:\Fotos"), PathBuf::from(r"D:\Archiv")]);
        assert_eq!(g.keep, 0);
        // bevorzugte Kopie ohne RAF: sie bleibt und bekommt das RAF der anderen
        let mut g = DupGroup { copies: vec![c(r"D:\Archiv", "A", vec![h(1)]), c(r"D:\y", "B", vec![h(1), h(2)])], keep: 0, reasons: vec![], manual: false, transfers: vec![], ..Default::default() };
        suggest(&mut g, &[PathBuf::from(r"D:\Archiv")]);
        assert_eq!(g.keep, 0);
        assert_eq!(g.removable().count(), 1);
        assert!(g.reasons.iter().any(|r| r.contains("übernimmt")), "{:?}", g.reasons);
    }

    #[test]
    fn higher_resolution_wins_over_preferred_folder() {
        let h = |b: u8| Some([b; 32]);
        let c = |folder: &str, files: Vec<Option<[u8; 32]>>, dims| Copy {
            folder: PathBuf::from(folder),
            stem: "A".into(),
            files: files.into_iter().enumerate().map(|(i, x)| (PathBuf::from(format!("{folder}\\A.{i}")), 10, x)).collect(),
            taken: None,
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims,
        };
        // gleiches RAF, JPG einmal verkleinert: groß gewinnt trotz bevorzugtem Ordner,
        // die kleine Fassung ist nicht byte-gleich und bleibt erhalten
        let mut g = DupGroup {
            copies: vec![c(r"D:\Pref", vec![h(1), h(2)], Some((1920, 1280))), c(r"D:\y", vec![h(1), h(3)], Some((6240, 4160)))],
            keep: 0,
            reasons: vec![],
            manual: false,
            transfers: vec![],
            ..Default::default()
        };
        suggest(&mut g, &[PathBuf::from(r"D:\Pref")]);
        assert_eq!(g.keep, 1);
        assert!(g.reasons[0].contains("6240×4160"), "{:?}", g.reasons);
        assert_eq!(g.removable().count(), 0);
        // eine Größe unbekannt: Auflösung zählt nicht, bevorzugter Ordner entscheidet
        g.copies[0].dims = None;
        suggest(&mut g, &[PathBuf::from(r"D:\Pref")]);
        assert_eq!(g.keep, 0);
    }

    #[test]
    fn event_folder_is_preferred_and_safe() {
        let c = |folder: &str, stem: &str| Copy {
            folder: PathBuf::from(folder),
            stem: stem.into(),
            files: vec![(PathBuf::from(format!("{folder}/{stem}.jpg")), 10, Some([1; 32]))],
            taken: Some("2016-07-01T10:00:00".into()),
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims: None,
        };
        // ohne Ereignis zuerst und mit Namensschema – trotzdem gewinnt der Ereignis-Ordner
        let mut g = DupGroup {
            copies: vec![c("D:/F/2016/07/20160701", "20160701_100000_A"), c("D:/F/2016/07/20160701_Geburt", "A")],
            keep: 0,
            reasons: vec![],
            manual: false,
            transfers: vec![],
            ..Default::default()
        };
        let prefs = [PathBuf::from("D:/F")];
        suggest(&mut g, &prefs);
        assert_eq!(g.keep, 1, "{:?}", g.reasons);
        assert!(g.reasons[0].contains("Ereignis"), "{:?}", g.reasons);
        // beide im bevorzugten Ordner, gelöscht wird nur der Ordner ohne Ereignis: sicher
        assert!(g.is_safe(&prefs));
        assert!(!is_event_variant(Path::new("D:/F/x/20160701_Geburt"), Path::new("D:/F/y/20160701")));
        assert!(!is_event_variant(Path::new("D:/F/20160701x"), Path::new("D:/F/20160701")));
    }

    #[test]
    fn folders_and_safe_groups() {
        let h = |b: u8| Some([b; 32]);
        let c = |folder: &str| Copy {
            folder: PathBuf::from(folder),
            stem: "A".into(),
            files: vec![(PathBuf::from(format!("{folder}\\A.jpg")), 10, h(1))],
            taken: None,
            rating: 0,
            pick: 0,
            persons: vec![],
            keywords: 0,
            albums: vec![],
            covered: false,
            dims: None,
        };
        let mut g = DupGroup { copies: vec![c(r"D:\y"), c(r"W:\Pref\2025"), c(r"d:\Y")], keep: 0, reasons: vec![], manual: false, transfers: vec![], ..Default::default() };
        assert_eq!(g.folders(), vec![PathBuf::from(r"D:\y"), PathBuf::from(r"W:\Pref\2025")]);
        let prefs = [PathBuf::from(r"W:\Pref")];
        suggest(&mut g, &prefs);
        assert_eq!(g.keep, 1);
        assert!(g.is_safe(&prefs));
        // ohne Bevorzugung nicht sicher
        assert!(!g.is_safe(&[]));
        // behaltene Kopie außerhalb, zu löschende im bevorzugten Ordner: nicht sicher
        g.set_keep(0);
        assert!(!g.is_safe(&prefs));
    }

    #[test]
    fn preferred_folders_are_stored_in_order() {
        let dir = std::env::temp_dir().join(format!("fotodups-pref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = lib_with(&dir, &[]);
        assert!(preferred(&lib).unwrap().is_empty());
        let v = vec![PathBuf::from(r"D:\b"), PathBuf::from(r"D:\a")];
        set_preferred(&lib, &v).unwrap();
        assert_eq!(preferred(&lib).unwrap(), v);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
