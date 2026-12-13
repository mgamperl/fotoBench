//! Abfragen auf der gemeinsamen Library (Schema in `fotocore::library`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;
use fotocore::album::{self, AlbumKind, Query};
use fotocore::library::{Kind, Library};
use fotocore::xmp::{ColorLabel, Labels, Pick};
use rusqlite::{params, OptionalExtension};

/// Eine Quelle in der Seitenleiste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Import(i64),
    Folder(PathBuf),
    /// Ganze Bibliothek (mit Filter = Suche)
    All,
    Album(i64),
    /// Alle Aufnahmen, auf denen eine Person bestätigt ist (Fenster „Personen“)
    Person(i64),
}

impl Source {
    /// Sucht über die ganze Bibliothek (Bewertungsfilter dann per SQL statt im Speicher).
    pub fn library_wide(&self, lib: &Library) -> bool {
        match self {
            Source::All | Source::Person(_) => true,
            Source::Album(id) => album::get(&lib.conn, *id).ok().flatten().is_some_and(|a| a.kind == AlbumKind::Dynamic),
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportInfo {
    pub id: i64,
    pub started: String,
    pub source: String,
    pub event: String,
    pub groups: i64,
}

#[derive(Debug, Clone)]
pub struct FolderInfo {
    pub path: PathBuf,
    pub groups: i64,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub path: PathBuf,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Analysis {
    pub focus: Option<(f32, f32)>,
    pub manual: bool,
    pub sharp_focus: Option<f32>,
    pub sharp_max: Option<f32>,
}

/// Eine Aufnahme: RAF/JPG/HIF gleichen Namens im gleichen Ordner.
#[derive(Debug, Clone)]
pub struct Group {
    pub folder: PathBuf,
    pub stem: String,
    pub members: Vec<Member>,
    pub taken: String,
    pub camera: String,
    pub lens: String,
    pub labels: Labels,
    /// Farbmarkierung (`xmp:Label`)
    pub color: ColorLabel,
    pub analysis: Option<Analysis>,
    /// Bildqualität und Serie (`fotocore::quality`); `Some` mit `m: None` = nicht messbar
    pub quality: Option<fotocore::quality::Row>,
    /// Stichwörter aus der Sidecar (Stand Library)
    pub keywords: Vec<String>,
    /// Bestätigte Personen (Gesichtserkennung)
    pub persons: Vec<String>,
}

impl Group {
    /// Als NSFW markiert (Stichwort `nsfw`)?
    pub fn nsfw(&self) -> bool {
        fotocore::nsfw::is_nsfw(&self.keywords)
    }
    pub fn key(&self) -> (String, String) {
        (self.folder.to_string_lossy().to_lowercase(), self.stem.to_lowercase())
    }
    fn of(&self, k: Kind) -> Option<&Path> {
        self.members.iter().find(|m| m.kind == k).map(|m| m.path.as_path())
    }
    pub fn jpeg(&self) -> Option<&Path> {
        self.of(Kind::Jpeg)
    }
    pub fn raw(&self) -> Option<&Path> {
        self.of(Kind::Raw)
    }
    /// Videodatei der Aufnahme (MOV, MP4 …)
    pub fn video(&self) -> Option<&Path> {
        self.of(Kind::Video)
    }
    /// Standbild einer Video-Aufnahme: PNG neben einem MOV/MP4 gleichen Namens (z. B.
    /// Bildschirmaufnahmen mit Vorschaubild). Nur wenn es kein JPG/RAW/HEIF gibt – bei
    /// Live-Fotos (JPG+MOV) bleibt das Foto die Hauptdatei.
    pub fn video_still(&self) -> Option<&Path> {
        self.video()?;
        if self.jpeg().is_some() || self.raw().is_some() || self.of(Kind::Heif).is_some() {
            return None;
        }
        self.of(Kind::Png)
    }
    /// Fotodatei für die Schärfe-Analyse (nie das Video).
    pub fn photo(&self) -> Option<&Path> {
        self.jpeg().or(self.of(Kind::Png)).or(self.raw())
    }
    /// Anzuzeigende Datei: JPG (Standard) bzw. RAW (wenn `raw` gewünscht oder kein JPG da);
    /// bei Videos das Video. Video+PNG: standardmäßig das Video, mit `raw` (Taste R) das PNG.
    pub fn display(&self, raw: bool) -> Option<&Path> {
        if let Some(still) = self.video_still() {
            return if raw { Some(still) } else { self.video() };
        }
        let photo = if raw { self.raw().or(self.jpeg()).or(self.of(Kind::Png)) } else { self.jpeg().or(self.of(Kind::Png)).or(self.raw()) };
        photo.or(self.video())
    }
    /// Kann man mit R umschalten? Liefert die Beschriftungen (Standard, Alternative).
    pub fn switch_labels(&self) -> Option<(&'static str, String)> {
        if self.video_still().is_some() {
            Some(("Video", "PNG".into()))
        } else if self.raw().is_some() && self.jpeg().is_some() {
            Some(("JPG", self.raw_label()))
        } else {
            None
        }
    }
    /// Endung der RAW-Datei zur Anzeige („RAF“, „NEF“, „CR3“ …), sonst „RAW“.
    pub fn raw_label(&self) -> String {
        self.raw().map(fotocore::group::ext_label).filter(|s| !s.is_empty()).unwrap_or_else(|| "RAW".into())
    }
    pub fn extensions(&self) -> Vec<String> {
        self.members.iter().filter_map(|m| m.path.extension().map(|e| e.to_string_lossy().to_string())).collect()
    }
    pub fn kinds_label(&self) -> String {
        let mut v: Vec<String> = self.extensions().iter().map(|e| e.to_uppercase()).collect();
        v.sort();
        v.dedup();
        v.join("+")
    }
}

/// Ab so vielen Aufnahmen lädt [`load_groups`] Stichwörter, Personen und Analyse gesammelt.
const BULK: usize = 300;

/// Dateiarten, die fotoLib anzeigt (Fotos und Videos).
pub const PHOTO_KINDS: &str = "('raw','jpeg','heif','png','video')";

pub fn imports(lib: &Library) -> Result<Vec<ImportInfo>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT i.id, i.started, i.source, i.event, COUNT(DISTINCT f.folder || '|' || f.stem)
         FROM imports i JOIN files f ON f.import_id = i.id AND f.kind IN {PHOTO_KINDS}
         WHERE {} GROUP BY i.id ORDER BY i.id DESC",
        fotocore::hidden::visible_sql("f")
    ))?;
    let rows = st.query_map([], |r| {
        Ok(ImportInfo { id: r.get(0)?, started: r.get(1)?, source: r.get(2)?, event: r.get(3)?, groups: r.get(4)? })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn folders(lib: &Library) -> Result<Vec<FolderInfo>> {
    let mut st = lib.conn.prepare(&format!(
        "SELECT folder, COUNT(DISTINCT stem) FROM files f WHERE kind IN {PHOTO_KINDS} AND {} GROUP BY folder ORDER BY folder DESC",
        fotocore::hidden::visible_sql("f")
    ))?;
    let rows = st.query_map([], |r| Ok(FolderInfo { path: PathBuf::from(r.get::<_, String>(0)?), groups: r.get(1)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Kennzahl, an der Änderungen der Library erkannt werden (neue Importe/Dateien).
pub fn change_stamp(lib: &Library) -> Result<(i64, i64, i64)> {
    Ok(lib.conn.query_row(
        "SELECT (SELECT IFNULL(MAX(id),0) FROM imports), (SELECT IFNULL(MAX(id),0) FROM files), (SELECT COUNT(*) FROM files)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

pub fn source_title(lib: &Library, src: &Source) -> String {
    match src {
        Source::Import(id) => lib
            .conn
            .query_row("SELECT started, source, event FROM imports WHERE id = ?1", [id], |r| {
                Ok(format!("Import {} {} {}", r.get::<_, String>(0)?.replace('T', " "), r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .unwrap_or_else(|_| format!("Import {id}"))
            .trim()
            .to_string(),
        Source::Folder(p) => p.display().to_string(),
        Source::All => fotocore::tr!("Alle Fotos").into(),
        Source::Album(id) => match album::get(&lib.conn, *id) {
            Ok(Some(a)) => format!("Album {}", a.name),
            _ => format!("Album {id}"),
        },
        Source::Person(id) => fotocore::tr!("Person: {name}", name = fotocore::faces::person_name(lib, *id).ok().flatten().unwrap_or_else(|| id.to_string())),
    }
}

/// Ordnet geladene Gruppen (aufsteigend nach Aufnahmezeit) für die Anzeige: „Alle Fotos“,
/// Suche, Alben und übergeordnete Ordner (Fotos aus mehreren Unterordnern) mit `newest`
/// neueste zuerst. Ein Ordner der untersten Ebene, Importe und Personen bleiben
/// chronologisch, weil man dort der Reihe nach sichtet.
///
/// `by_folder`: ein Ordner mit Unterordnern wird nach Unterordnern gegliedert (Unterordner
/// nach Namen, mit `newest` absteigend; darin chronologisch). Gibt zurück, ob so gegliedert wurde.
pub fn apply_order(groups: &mut [Group], src: &Source, newest: bool, by_folder: bool) -> bool {
    let wide = match src {
        Source::All | Source::Album(_) => true,
        Source::Folder(p) => groups.iter().any(|g| !g.folder.as_os_str().eq_ignore_ascii_case(p.as_os_str())),
        _ => false,
    };
    if by_folder && wide && matches!(src, Source::Folder(_)) {
        // stabil: innerhalb eines Unterordners bleibt die Ladereihenfolge (chronologisch)
        groups.sort_by_cached_key(|g| g.folder.to_string_lossy().to_lowercase());
        if newest {
            // Ordnerblöcke umdrehen, Fotos darin nicht
            let mut blocks: Vec<Vec<Group>> = Vec::new();
            for g in groups.iter() {
                match blocks.last_mut() {
                    Some(b) if b[0].folder == g.folder => b.push(g.clone()),
                    _ => blocks.push(vec![g.clone()]),
                }
            }
            for (slot, g) in groups.iter_mut().zip(blocks.into_iter().rev().flatten()) {
                *slot = g;
            }
        }
        return true;
    }
    if newest && wide {
        groups.reverse();
    }
    false
}

/// Lädt alle Gruppen einer Quelle, gefiltert mit `query`, sortiert nach Aufnahmezeit.
/// Bei Quellen über die ganze Bibliothek filtert auch die Bewertung per SQL,
/// sonst filtert der Aufrufer die Bewertung im Speicher.
pub fn load_groups(lib: &Library, src: &Source, query: &Query) -> Result<Vec<Group>> {
    load_groups_with(lib, src, query, BULK)
}

fn load_groups_with(lib: &Library, src: &Source, query: &Query, bulk: usize) -> Result<Vec<Group>> {
    use rusqlite::types::Value;
    let wide = src.library_wide(lib);
    let (qcond, qargs) = query.sql(wide);
    let mut args: Vec<Value> = Vec::new();
    let scond = match src {
        Source::Import(id) => {
            args.push(Value::Integer(*id));
            "(f.folder, f.stem) IN (SELECT folder, stem FROM files WHERE import_id = ?)".to_string()
        }
        Source::Folder(p) => {
            // Ordner samt Unterordnern als Bereich `…\` bis `…]` (`]` folgt auf `\`): nutzt den
            // Index files_group sicher, anders als LIKE (mit LIKE dauerte das Laden ~600 ms)
            let f = p.to_string_lossy().to_string();
            let base = f.trim_end_matches('\\');
            args.push(Value::Text(f.clone()));
            args.push(Value::Text(format!("{base}\\")));
            args.push(Value::Text(format!("{base}]")));
            "(f.folder = ? OR (f.folder >= ? AND f.folder < ?))".to_string()
        }
        Source::All => "1".to_string(),
        Source::Album(id) => {
            if wide {
                "1".to_string()
            } else {
                args.push(Value::Integer(*id));
                album::STATIC_MEMBER_SQL.to_string()
            }
        }
        Source::Person(id) => {
            args.push(Value::Integer(*id));
            "(f.folder, f.stem) IN (SELECT folder, stem FROM faces WHERE person_id = ? AND state = 'confirmed')".to_string()
        }
    };
    // Ausgeblendete Ordner und Alben
    let scond = format!("{scond} AND {}", fotocore::hidden::visible_sql("f"));
    args.extend(qargs.into_iter().map(Value::Text));
    let sql = format!(
        "SELECT f.folder, f.stem, f.path, f.kind, IFNULL(f.taken,''), f.camera, f.lens,
                l.rating, l.pick, l.to_delete, f.mtime, l.color
         FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         WHERE f.kind IN {PHOTO_KINDS} AND {scond} AND {qcond}
         ORDER BY f.taken, f.stem, f.kind"
    );
    let t0 = std::time::Instant::now();
    let mut st = lib.conn.prepare(&sql)?;
    let mut rows = st.query(rusqlite::params_from_iter(args))?;
    let mut mtimes: HashMap<PathBuf, i64> = HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    while let Some(r) = rows.next()? {
        let folder: String = r.get(0)?;
        let stem: String = r.get(1)?;
        let path = PathBuf::from(r.get::<_, String>(2)?);
        let kind = match r.get::<_, String>(3)?.as_str() {
            "raw" => Kind::Raw,
            "jpeg" => Kind::Jpeg,
            "png" => Kind::Png,
            "video" => Kind::Video,
            _ => Kind::Heif,
        };
        let key = (folder.to_lowercase(), stem.to_lowercase());
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Group {
                folder: PathBuf::from(&folder),
                stem: stem.clone(),
                members: Vec::new(),
                taken: String::new(),
                camera: String::new(),
                lens: String::new(),
                labels: Labels::default(),
                color: ColorLabel::None,
                analysis: None,
                quality: None,
                keywords: Vec::new(),
                persons: Vec::new(),
            });
            groups.len() - 1
        });
        let g = &mut groups[i];
        mtimes.insert(path.clone(), r.get(10)?);
        g.members.push(Member { path, kind });
        let taken: String = r.get(4)?;
        if g.taken.is_empty() || (!taken.is_empty() && taken < g.taken) {
            g.taken = taken;
        }
        let camera: String = r.get(5)?;
        if g.camera.is_empty() {
            g.camera = camera;
        }
        let lens: String = r.get(6)?;
        if g.lens.is_empty() {
            g.lens = lens;
        }
        if let Some(rating) = r.get::<_, Option<i64>>(7)? {
            g.labels = Labels {
                rating: rating.clamp(0, 5) as u8,
                pick: Pick::from_i64(r.get::<_, i64>(8)?),
                to_delete: r.get::<_, i64>(9)? != 0,
            };
            g.color = ColorLabel::from_i64(r.get::<_, Option<i64>>(11)?.unwrap_or(0));
        }
    }
    groups.sort_by(|a, b| a.taken.cmp(&b.taken).then_with(|| a.stem.cmp(&b.stem)));
    let t_main = t0.elapsed();
    let person_vis = fotocore::hidden::person_visible("p");
    if groups.len() > bulk {
        // Viele Aufnahmen: Zusatzdaten in je einer Abfrage statt drei Abfragen je Aufnahme
        let index: HashMap<(String, String), usize> = groups.iter().enumerate().map(|(i, g)| (g.key(), i)).collect();
        let at = |folder: &str, stem: &str| index.get(&(folder.to_lowercase(), stem.to_lowercase())).copied();
        {
            let mut st = lib.conn.prepare(&format!(
                "SELECT k.folder, k.stem, k.keyword FROM keywords k WHERE {} ORDER BY k.rowid",
                fotocore::hidden::keyword_visible("k")
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(i) = at(r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?) {
                    groups[i].keywords.push(r.get(2)?);
                }
            }
        }
        {
            let mut st = lib.conn.prepare(&format!(
                "SELECT DISTINCT x.folder, x.stem, p.name FROM faces x JOIN persons p ON p.id = x.person_id
                 WHERE x.state = 'confirmed' AND p.ignored = 0 AND {person_vis} ORDER BY p.name"
            ))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(i) = at(r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?) {
                    let name: String = r.get(2)?;
                    if !groups[i].persons.contains(&name) {
                        groups[i].persons.push(name);
                    }
                }
            }
        }
        {
            let mut want: HashMap<&str, (usize, i64)> = HashMap::new();
            for (i, g) in groups.iter().enumerate() {
                if let Some(p) = g.photo()
                    && let (Some(s), Some(&mt)) = (p.to_str(), mtimes.get(p))
                {
                    want.insert(s, (i, mt));
                }
            }
            let mut found: Vec<(usize, Analysis)> = Vec::new();
            let mut st = lib.conn.prepare("SELECT path, mtime, focus_x, focus_y, manual, sharp_focus, sharp_max FROM analysis")?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(&(i, mt)) = want.get(r.get_ref(0)?.as_str()?)
                    && r.get::<_, i64>(1)? == mt
                {
                    let fx: Option<f64> = r.get(2)?;
                    let fy: Option<f64> = r.get(3)?;
                    found.push((
                        i,
                        Analysis {
                            focus: fx.zip(fy).map(|(x, y)| (x as f32, y as f32)),
                            manual: r.get::<_, i64>(4)? != 0,
                            sharp_focus: r.get::<_, Option<f64>>(5)?.map(|v| v as f32),
                            sharp_max: r.get::<_, Option<f64>>(6)?.map(|v| v as f32),
                        },
                    ));
                }
            }
            for (i, a) in found {
                groups[i].analysis = Some(a);
            }
        }
        // Qualität (auch veraltete Werte – die Hintergrundmessung bringt sie auf Stand)
        for (k, q) in fotocore::quality::load_all(&lib.conn)? {
            if let Some(&i) = index.get(&k) {
                groups[i].quality = Some(q);
            }
        }
    } else {
        let mut persons = lib.conn.prepare_cached(&format!(
            "SELECT DISTINCT p.name FROM faces x JOIN persons p ON p.id = x.person_id
             WHERE x.folder = ?1 AND x.stem = ?2 AND +x.state = 'confirmed' AND p.ignored = 0 AND {person_vis} ORDER BY p.name"
        ))?;
        for g in &mut groups {
            // mtime aus der Library statt vom Datenträger: auch große Suchergebnisse laden schnell
            if let Some(p) = g.photo() {
                g.analysis = mtimes.get(p).map(|&mt| analysis_at(lib, p, mt)).transpose()?.flatten();
            }
            let folder = g.folder.to_string_lossy();
            g.quality = fotocore::quality::load_one(&lib.conn, &folder, &g.stem)?;
            g.keywords = fotocore::keywords::of_group(&lib.conn, &folder, &g.stem)?;
            g.persons = persons.query_map(params![folder, g.stem], |r| r.get(0))?.collect::<Result<_, _>>()?;
        }
    }
    let msg = format!("load_groups {src:?}: {} Gruppen, Abfrage {t_main:?}, gesamt {:?}", groups.len(), t0.elapsed());
    if cfg!(test) { eprintln!("{msg}") } else if t0.elapsed().as_millis() > 300 { log::info!("{msg}") }
    Ok(groups)
}

fn mtime(p: &Path) -> Option<i64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

use fotocore::rating::newest_source;

/// Gleicht die Bewertungen mit den Sidecars ab (geänderte Sidecars werden neu gelesen).
/// Gibt die Anzahl aktualisierter Gruppen zurück.
///
/// Zwei Phasen, damit die Library nicht gesperrt bleibt, während Sidecars von der Platte
/// gelesen werden: erst ohne Transaktion lesen (Leser blockieren in WAL niemanden), dann
/// in kurzen `BEGIN IMMEDIATE`-Paketen schreiben.
pub fn sync_labels(lib: &Library, groups: &mut [Group]) -> Result<usize> {
    enum LabelUpd {
        Keep,
        /// Sidecar gelöscht: Bewertung behalten, nur Zeitstempel nachziehen
        Clear,
        Store(Labels, ColorLabel, i64),
    }
    struct Pending {
        gi: usize,
        folder: String,
        keywords: Option<(Vec<String>, i64)>,
        labels: LabelUpd,
    }
    let mut pending: Vec<Pending> = Vec::new();
    {
        let mut get = lib.conn.prepare("SELECT xmp_mtime, kw_mtime FROM labels WHERE folder = ?1 AND stem = ?2")?;
        for (gi, g) in groups.iter().enumerate() {
            let folder = g.folder.to_string_lossy().to_string();
            let row: Option<(i64, i64)> = get.query_row(params![folder, g.stem], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let stored = row.map(|r| r.0);
            let kw_stored = row.map_or(-1, |r| r.1);
            let newest = newest_source(&g.folder, &g.stem, &g.extensions());
            let mt = newest.as_ref().map_or(0, |(_, m)| *m);
            if stored == Some(mt) && kw_stored == mt {
                continue;
            }
            let read = match fotocore::keywords::read_group(&g.folder, &g.stem, &g.extensions()) {
                Ok(r) => r,
                Err(e) => {
                    log::warn!("{}\\{}: {e:#}", g.folder.display(), g.stem);
                    continue;
                }
            };
            let keywords = (kw_stored != read.mtime).then(|| (read.keywords.clone(), read.mtime));
            let labels = if stored == Some(read.mtime) {
                LabelUpd::Keep
            } else if stored.is_some() && read.labels.is_none() {
                LabelUpd::Clear
            } else {
                LabelUpd::Store(read.labels.unwrap_or_default(), read.color, read.mtime)
            };
            if keywords.is_some() || !matches!(labels, LabelUpd::Keep) {
                pending.push(Pending { gi, folder, keywords, labels });
            }
        }
    }
    let mut changed = 0;
    for chunk in pending.chunks(100) {
        write_retry(lib, || {
            for p in chunk {
                let stem = &groups[p.gi].stem;
                if let Some((kws, mt)) = &p.keywords {
                    fotocore::keywords::store(&lib.conn, &p.folder, stem, kws, *mt)?;
                }
                match &p.labels {
                    LabelUpd::Keep => {}
                    LabelUpd::Clear => {
                        lib.conn.execute("UPDATE labels SET xmp_mtime = 0 WHERE folder = ?1 AND stem = ?2", params![p.folder, stem])?;
                    }
                    LabelUpd::Store(l, c, mt) => fotocore::rating::store_with_color(&lib.conn, &p.folder, stem, l, *c, *mt)?,
                }
            }
            Ok(())
        })?;
        for p in chunk {
            let g = &mut groups[p.gi];
            if p.keywords.is_some() {
                g.keywords = fotocore::keywords::of_group(&lib.conn, &p.folder, &g.stem)?;
            }
            if let LabelUpd::Store(l, c, _) = &p.labels
                && (g.labels != *l || g.color != *c)
            {
                g.labels = *l;
                g.color = *c;
                changed += 1;
            }
        }
    }
    Ok(changed)
}

/// Speichert eine Bewertung nach dem Schreiben der Sidecar.
#[allow(dead_code)]
pub fn store_labels(lib: &Library, folder: &Path, stem: &str, exts: &[String], l: &Labels) -> Result<()> {
    fotocore::rating::store_labels(lib, folder, stem, exts, l)
}

#[allow(dead_code)]
pub fn analysis(lib: &Library, path: &Path) -> Result<Option<Analysis>> {
    let Some(mt) = mtime(path) else { return Ok(None) };
    analysis_at(lib, path, mt)
}

fn analysis_at(lib: &Library, path: &Path, mt: i64) -> Result<Option<Analysis>> {
    Ok(lib
        .conn
        .query_row(
            "SELECT focus_x, focus_y, manual, sharp_focus, sharp_max FROM analysis WHERE path = ?1 AND mtime = ?2",
            params![path.to_string_lossy(), mt],
            |r| {
                let fx: Option<f64> = r.get(0)?;
                let fy: Option<f64> = r.get(1)?;
                Ok(Analysis {
                    focus: fx.zip(fy).map(|(x, y)| (x as f32, y as f32)),
                    manual: r.get::<_, i64>(2)? != 0,
                    sharp_focus: r.get::<_, Option<f64>>(3)?.map(|v| v as f32),
                    sharp_max: r.get::<_, Option<f64>>(4)?.map(|v| v as f32),
                })
            },
        )
        .optional()?)
}

pub fn store_analysis(lib: &Library, path: &Path, a: &Analysis) -> Result<()> {
    let mt = mtime(path).unwrap_or(0);
    lib.conn.execute(
        "INSERT OR REPLACE INTO analysis (path, mtime, focus_x, focus_y, manual, sharp_focus, sharp_max)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            path.to_string_lossy(),
            mt,
            a.focus.map(|f| f.0 as f64),
            a.focus.map(|f| f.1 as f64),
            a.manual as i64,
            a.sharp_focus.map(|v| v as f64),
            a.sharp_max.map(|v| v as f64)
        ],
    )?;
    Ok(())
}

pub fn roots(lib: &Library) -> Result<Vec<PathBuf>> {
    let mut st = lib.conn.prepare("SELECT path FROM roots ORDER BY path")?;
    let rows = st.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Durchsucht einen Ordner rekursiv und trägt neue/geänderte Fotos und Videos in die Library ein.
/// `progress` wird mit (gefunden, neu) aufgerufen. Versteckte Ordner (`.dtrash` …) werden übersprungen.
pub fn scan_root(lib: &Library, root: &Path, mut progress: impl FnMut(usize, usize)) -> Result<usize> {
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    // Ausgeblendete Ordner nicht durchsuchen
    let hidden = if fotocore::hidden::revealed() { fotocore::hidden::Hidden::default() } else { fotocore::hidden::Hidden::load(&lib.conn)? };
    if hidden.folder_hidden(root) {
        return Ok(0);
    }
    lib.conn.execute("INSERT OR IGNORE INTO roots (path, added) VALUES (?1, ?2)", params![root.to_string_lossy(), now])?;
    // Aus der Library entfernte Ordner überspringen (außer der Ordner wird selbst eingelesen)
    let excluded: Vec<PathBuf> = lib.excluded_folders()?.into_iter().filter(|e| !fotocore::library::path_under(root, e)).collect();
    let mut files = Vec::new();
    walk(root, &hidden, &excluded, &mut files);
    let mut known: HashMap<String, (i64, i64)> = HashMap::new();
    {
        let mut st = lib.conn.prepare("SELECT path, size, mtime FROM files")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))))?;
        for row in rows {
            let (p, v) = row?;
            known.insert(p, v);
        }
    }
    // Geänderte/neue Dateien ermitteln
    let todo: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            let Ok(md) = std::fs::metadata(p) else { return false };
            let mt = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            known.get(&p.to_string_lossy().to_lowercase()) != Some(&(md.len() as i64, mt))
        })
        .collect();
    let skipped = files.len() - todo.len();
    progress(skipped, 0);
    let mut import_id = None;
    let mut added = 0;
    // In kleinen Paketen schreiben: Metadaten außerhalb der Transaktion lesen, dann kurz
    // mit BEGIN IMMEDIATE sperren (wartet per busy_timeout, statt sofort zu scheitern).
    // So blockiert der Scan weder die Vorschau-Threads noch fotoSync, und ein Fehler
    // verwirft höchstens das aktuelle Paket.
    for chunk in todo.chunks(50) {
        let metas: Vec<_> = chunk.iter().map(|p| fotocore::meta::read(p, fotocore::group::is_video(p))).collect();
        write_retry(lib, || {
            let imp = match import_id {
                Some(id) => id,
                None => {
                    let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    lib.new_import("Ordner", &name)?
                }
            };
            for (p, meta) in chunk.iter().zip(&metas) {
                let known_before = known.contains_key(&p.to_string_lossy().to_lowercase());
                lib.upsert_file(p, meta, "", if known_before { None } else { Some(imp) })?;
            }
            import_id = Some(imp);
            Ok(())
        })?;
        added += chunk.len();
        progress(skipped + added, added);
    }
    Ok(added)
}

/// Führt Schreibzugriffe in einer `BEGIN IMMEDIATE`-Transaktion aus; ist die
/// Datenbank trotz Wartezeit belegt, wird bis zu fünfmal erneut versucht.
fn write_retry(lib: &Library, mut f: impl FnMut() -> Result<()>) -> Result<()> {
    let mut attempt = 0;
    loop {
        let res = lib.conn.execute_batch("BEGIN IMMEDIATE").map_err(anyhow::Error::from).and_then(|_| f());
        match res {
            Ok(()) => {
                lib.conn.execute_batch("COMMIT")?;
                return Ok(());
            }
            Err(e) => {
                let _ = lib.conn.execute_batch("ROLLBACK");
                let busy = e.chain().any(|c| {
                    c.downcast_ref::<rusqlite::Error>().is_some_and(|re| {
                        matches!(re.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
                    })
                });
                attempt += 1;
                if !busy || attempt >= 5 {
                    return Err(e);
                }
                log::warn!("Library belegt, neuer Versuch ({attempt}): {e:#}");
                std::thread::sleep(std::time::Duration::from_millis(500 * attempt));
            }
        }
    }
}

fn walk(dir: &Path, hidden: &fotocore::hidden::Hidden, excluded: &[PathBuf], out: &mut Vec<PathBuf>) {
    if hidden.folder_hidden(dir) || excluded.iter().any(|e| fotocore::library::path_under(dir, e)) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.starts_with('$') || name.eq_ignore_ascii_case("System Volume Information") {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&p, hidden, excluded, out);
        } else if ft.is_file() {
            let ext = p.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
            if matches!(Kind::from_ext(&ext), Kind::Raw | Kind::Jpeg | Kind::Heif | Kind::Png | Kind::Video) && !hidden.file_hidden(&p) {
                out.push(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fotocore::xmp;
    use fotocore::meta::Meta;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotorating-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn library_order_newest_first() {
        let mk = |stem: &str, taken: &str| Group { stem: stem.into(), taken: taken.into(), ..group_of(&[]) };
        let base = vec![mk("ohne", ""), mk("A", "2020-01-01 10:00:00"), mk("B", "2024-05-01 10:00:00")];
        let stems = |g: &[Group]| g.iter().map(|g| g.stem.clone()).collect::<Vec<_>>();
        let mut g = base.clone();
        apply_order(&mut g, &Source::All, true, false);
        assert_eq!(stems(&g), ["B", "A", "ohne"]);
        let mut g = base.clone();
        apply_order(&mut g, &Source::Album(1), false, false);
        assert_eq!(stems(&g), ["ohne", "A", "B"]);
        // Ordner der untersten Ebene bleiben chronologisch …
        let mut g = base.clone();
        apply_order(&mut g, &Source::Folder(PathBuf::from("X")), true, false);
        assert_eq!(stems(&g), ["ohne", "A", "B"]);
        // … übergeordnete (Fotos aus Unterordnern) folgen der Library-Sortierung
        let mut g = base.clone();
        g[2].folder = PathBuf::from(r"X\2024");
        apply_order(&mut g, &Source::Folder(PathBuf::from("x")), true, false);
        assert_eq!(stems(&g), ["B", "A", "ohne"]);
        // nach Unterordnern gegliedert: Ordnerblöcke (neueste zuerst), darin chronologisch
        let mut g = vec![mk("a1", "2023-01-01"), mk("b1", "2023-02-01"), mk("a2", "2023-03-01"), mk("b2", "2023-04-01"), mk("c1", "2023-05-01")];
        for (i, f) in ["X\\01", "X\\02", "X\\01", "X\\02", "X"].iter().enumerate() {
            g[i].folder = PathBuf::from(f);
        }
        let mut n = g.clone();
        assert!(apply_order(&mut n, &Source::Folder(PathBuf::from("X")), true, true));
        assert_eq!(stems(&n), ["b1", "b2", "a1", "a2", "c1"]);
        let mut o = g.clone();
        assert!(apply_order(&mut o, &Source::Folder(PathBuf::from("X")), false, true));
        assert_eq!(stems(&o), ["c1", "a1", "a2", "b1", "b2"]);
        // nur ein Ordner oder andere Quellen: nicht gegliedert
        assert!(!apply_order(&mut g.clone(), &Source::All, true, true));
    }

    fn group_of(files: &[(&str, Kind)]) -> Group {
        Group {
            folder: PathBuf::from("X"),
            stem: "S".into(),
            members: files.iter().map(|(p, k)| Member { path: PathBuf::from(p), kind: *k }).collect(),
            taken: String::new(),
            camera: String::new(),
            lens: String::new(),
            labels: Labels::default(),
            color: ColorLabel::None,
            analysis: None,
            quality: None,
            keywords: Vec::new(),
            persons: Vec::new(),
        }
    }

    #[test]
    fn video_with_png_plays_video_and_switches_to_png() {
        let g = group_of(&[("S.png", Kind::Png), ("S.mp4", Kind::Video)]);
        assert_eq!(g.display(false), Some(Path::new("S.mp4")));
        assert_eq!(g.display(true), Some(Path::new("S.png")));
        assert_eq!(g.switch_labels(), Some(("Video", "PNG".to_string())));
        assert_eq!(g.photo(), Some(Path::new("S.png")));
        // Live-Foto (JPG+MOV): das Foto bleibt Standard
        let live = group_of(&[("S.jpg", Kind::Jpeg), ("S.mov", Kind::Video)]);
        assert_eq!(live.display(false), Some(Path::new("S.jpg")));
        assert_eq!(live.video_still(), None);
        // JPG+RAF unverändert
        let jr = group_of(&[("S.jpg", Kind::Jpeg), ("S.raf", Kind::Raw)]);
        assert_eq!(jr.display(true), Some(Path::new("S.raf")));
        assert_eq!(jr.switch_labels(), Some(("JPG", "RAF".to_string())));
        assert_eq!(group_of(&[("S.mov", Kind::Video)]).switch_labels(), None);
    }

    #[test]
    fn folder_includes_subfolders() {
        let d = tmpdir("subfolders");
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        // `2016_alt` beginnt wie `2016`, ist aber kein Unterordner; `_` darf im LIKE nicht als Joker wirken
        for rel in ["2016/A.JPG", "2016/07/B.JPG", "2016/07/x_y/C.JPG", "2016_alt/D.JPG", "2016x/E.JPG"] {
            let p = d.join(rel.replace('/', "\\"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
            lib.upsert_file(&p, &Meta::default(), p.file_name().unwrap().to_str().unwrap(), None).unwrap();
        }
        let stems = |folder: &str| {
            let mut v: Vec<String> = load_groups(&lib, &Source::Folder(d.join(folder)), &Query::default()).unwrap().into_iter().map(|g| g.stem).collect();
            v.sort();
            v
        };
        assert_eq!(stems("2016"), ["A", "B", "C"]);
        assert_eq!(stems("2016\\07"), ["B", "C"]);
        assert_eq!(stems("2016_alt"), ["D"]);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn groups_and_labels() {
        let d = tmpdir("db");
        let photos = d.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for n in ["A.RAF", "A.JPG", "B.JPG", "C.HIF", "V.MOV"] {
            std::fs::write(photos.join(n), b"x").unwrap();
        }
        let lib = Library::open(&d.join("lib.sqlite")).unwrap();
        let imp = lib.new_import("X-T5", "Test").unwrap();
        for n in ["A.RAF", "A.JPG", "B.JPG", "C.HIF", "V.MOV"] {
            lib.upsert_file(&photos.join(n), &Meta::default(), n, Some(imp)).unwrap();
        }
        let mut gs = load_groups(&lib, &Source::Import(imp), &Query::default()).unwrap();
        assert_eq!(gs.len(), 4);
        // Videos sind eigene Aufnahmen und werden als Video angezeigt
        let v = gs.iter().find(|g| g.stem == "V").unwrap();
        assert_eq!(v.video(), Some(photos.join("V.MOV").as_path()));
        assert_eq!(v.display(false), v.video());
        let a = gs.iter().find(|g| g.stem == "A").unwrap();
        assert_eq!(a.members.len(), 2);
        assert_eq!(a.display(false).unwrap().extension().unwrap(), "JPG");
        assert_eq!(a.display(true).unwrap().extension().unwrap(), "RAF");

        // Sidecar von außen (z. B. digiKam) wird übernommen
        let l = Labels { rating: 4, pick: Pick::Accepted, to_delete: false };
        xmp::write_sidecar(&photos.join("A.xmp"), &l).unwrap();
        assert_eq!(sync_labels(&lib, &mut gs).unwrap(), 1);
        assert_eq!(sync_labels(&lib, &mut gs).unwrap(), 0);
        let gs2 = load_groups(&lib, &Source::Import(imp), &Query::default()).unwrap();
        assert_eq!(gs2.iter().find(|g| g.stem == "A").unwrap().labels, l);
        assert_eq!(imports(&lib).unwrap()[0].groups, 4);
        assert_eq!(folders(&lib).unwrap()[0].groups, 4);

        // Farbe aus einer fremden Sidecar (Lightroom) und NSFW-Stichwort
        let lr = std::fs::read_to_string(photos.join("A.xmp")).unwrap().replace("rdf:about=\"\"", "rdf:about=\"\" xmp:Label=\"Green\"");
        std::fs::write(photos.join("A.xmp"), lr).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
        std::fs::File::options().write(true).open(photos.join("A.xmp")).unwrap().set_modified(later).unwrap();
        assert_eq!(sync_labels(&lib, &mut gs).unwrap(), 1);
        assert_eq!(gs.iter().find(|g| g.stem == "A").unwrap().color, fotocore::xmp::ColorLabel::Green);
        let green = Query { color: Some(fotocore::xmp::ColorLabel::Green), ..Query::default() };
        assert_eq!(load_groups(&lib, &Source::Import(imp), &green).unwrap().len(), 1);
        let folder = photos.to_string_lossy().to_string();
        // nicht von „NSFW ausblenden“ in der echten fotorating.toml abhängen
        fotocore::nsfw::set_hidden(false);
        fotocore::rating::store_keyword(&lib.conn, &folder, "B", fotocore::nsfw::KEYWORD, true).unwrap();
        let b = load_groups(&lib, &Source::Import(imp), &Query::default()).unwrap().into_iter().find(|g| g.stem == "B").unwrap();
        assert!(b.nsfw());
        let (cond, _) = Query::default().sql_nsfw(true, true);
        assert!(cond.contains("nsfw"));
        fotocore::rating::store_keyword(&lib.conn, &folder, "B", fotocore::nsfw::KEYWORD, false).unwrap();

        // Ordner scannen: nichts Neues
        assert_eq!(scan_root(&lib, &photos, |_, _| {}).unwrap(), 0);
        std::fs::write(photos.join("D.JPG"), b"y").unwrap();
        // Videos kommen beim Einlesen eines Ordners mit (auch MKV, MTS …)
        std::fs::write(photos.join("W.mkv"), b"y").unwrap();
        assert_eq!(scan_root(&lib, &photos, |_, _| {}).unwrap(), 2);
        let kind: String = lib.conn.query_row("SELECT kind FROM files WHERE stem = 'W'", [], |r| r.get(0)).unwrap();
        assert_eq!(kind, "video");
        assert_eq!(roots(&lib).unwrap().len(), 1);

        // fotoSync benennt um (Dateien + Sidecar): Bewertung kommt aus der Sidecar am neuen Ort
        let moved = d.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        for n in ["A.RAF", "A.JPG"] {
            let new = moved.join(n.replace('A', "E"));
            std::fs::rename(photos.join(n), &new).unwrap();
            lib.move_file(&photos.join(n), &new).unwrap();
        }
        std::fs::rename(photos.join("A.xmp"), moved.join("E.xmp")).unwrap();
        let mut gs3 = load_groups(&lib, &Source::Folder(moved.clone()), &Query::default()).unwrap();
        assert_eq!(gs3.len(), 1);
        sync_labels(&lib, &mut gs3).unwrap();
        assert_eq!(gs3[0].labels, l);

        // LightCraft bewertet das JPG neben dem RAW in `<stem>.JPG.xmp`: die neuere Sidecar zählt
        let jpg_side = moved.join("E.JPG.xmp");
        let lc = Labels { rating: 1, pick: Pick::Rejected, to_delete: false };
        xmp::write_sidecar(&jpg_side, &lc).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(&jpg_side).unwrap().set_modified(later).unwrap();
        assert_eq!(sync_labels(&lib, &mut gs3).unwrap(), 1);
        assert_eq!(gs3[0].labels, lc);
        assert_eq!(sync_labels(&lib, &mut gs3).unwrap(), 0);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// Zeitmessung auf einer Library-Kopie: `FOTO_BENCH_DB=<pfad> cargo test --release -p fotorating bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn load_all_timing() {
        let Some(p) = std::env::var_os("FOTO_BENCH_DB") else { return };
        let lib = Library::open(Path::new(&p)).unwrap();
        let t = std::time::Instant::now();
        let n = imports(&lib).unwrap().len();
        eprintln!("imports {n}: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let n = folders(&lib).unwrap().len();
        eprintln!("folders {n}: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let n = fotocore::faces::persons(&lib).unwrap().len();
        eprintln!("persons {n}: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let n = fotocore::keywords::all(&lib.conn).unwrap().len();
        eprintln!("keywords::all {n}: {:?}", t.elapsed());
        let a = load_groups_with(&lib, &Source::All, &Query::default(), 0).unwrap();
        let b = load_groups_with(&lib, &Source::All, &Query::default(), usize::MAX).unwrap();
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!((&x.key(), &x.keywords, &x.persons, x.analysis), (&y.key(), &y.keywords, &y.persons, y.analysis));
        }
        eprintln!("gesammelt == einzeln: {} Gruppen, {} mit Stichwörtern, {} mit Personen, {} mit Analyse", a.len(),
            a.iter().filter(|g| !g.keywords.is_empty()).count(), a.iter().filter(|g| !g.persons.is_empty()).count(), a.iter().filter(|g| g.analysis.is_some()).count());
        // Ordner samt Unterordnern (FOTO_BENCH_FOLDER): muss über den Index gehen
        if let Some(f) = std::env::var_os("FOTO_BENCH_FOLDER") {
            for _ in 0..2 {
                let t = std::time::Instant::now();
                let gs = load_groups(&lib, &Source::Folder(PathBuf::from(&f)), &Query::default()).unwrap();
                eprintln!("Ordner {f:?}: {} Gruppen in {:?}", gs.len(), t.elapsed());
            }
        }
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let mut gs = load_groups(&lib, &Source::All, &Query::default()).unwrap();
            let load = t.elapsed();
            let t = std::time::Instant::now();
            let n = sync_labels(&lib, &mut gs).unwrap();
            eprintln!("Alle Fotos: {} Gruppen, load_groups {:?}, sync_labels {:?} ({n} geändert)", gs.len(), load, t.elapsed());
        }
    }
}
