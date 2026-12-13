//! Statistik über die Library: Umfang, Zeitraum, Kameras, Personen, Orte (Ereignisse) und
//! Bewertungen ([`compute`]) sowie der Stand der Auswertungen – Qualitätsmessung, KI-Bewertung,
//! Gesichtersuche ([`analysis`]).
//!
//! Alles kommt aus dem Index (`library.sqlite`), keine Datei wird gelesen. Ausgeblendete Inhalte
//! zählen nicht mit, NSFW-markierte nicht bei „NSFW ausblenden“.
//! „Orte“ sind die Ereignisnamen der Ordner (`20130828_Hamburg` → „Hamburg“), denn GPS-
//! Positionen stehen nicht im Index.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use rusqlite::Connection;

/// Anzahl und Größe (z. B. je Dateiart oder Jahr).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Count {
    pub name: String,
    /// Aufnahmen (bei Dateiarten: Dateien)
    pub count: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Aufnahmen (Ordner + Dateiname ohne Endung)
    pub groups: i64,
    pub files: i64,
    pub bytes: i64,
    pub folders: i64,
    /// Dateien je Art (raw, jpeg, heif, video …), größte zuerst
    pub kinds: Vec<Count>,
    /// früheste und späteste Aufnahmezeit (ISO 8601)
    pub first: Option<String>,
    pub last: Option<String>,
    /// Aufnahmen ohne Aufnahmedatum
    pub undated: i64,
    /// Aufnahmen und Größe je Jahr, aufsteigend
    pub years: Vec<Count>,
    /// Aufnahmen je Monat (`JJJJ-MM`), aufsteigend, nur Monate mit Aufnahmen
    pub months: Vec<Count>,
    /// häufigste Kameras (Aufnahmen)
    pub cameras: Vec<Count>,
    /// häufigste Objektive (Aufnahmen)
    pub lenses: Vec<Count>,
    /// häufigste Stichwörter (Aufnahmen)
    pub keywords: Vec<Count>,
    /// Personen mit bestätigten Gesichtern
    pub persons: i64,
    /// Aufnahmen mit mindestens einer bestätigten Person
    pub with_persons: i64,
    /// Personen nach Zahl ihrer Aufnahmen
    pub top_persons: Vec<Count>,
    /// Orte/Ereignisse aus den Ordnernamen nach Zahl der Aufnahmen
    pub places: Vec<Count>,
    /// Sterne 1..=5 (Index 0 = 1 Stern)
    pub stars: [i64; 5],
    pub picks: i64,
    pub rejects: i64,
}

/// Höchstens so viele Einträge in den Ranglisten.
pub const TOP: usize = 15;

/// Statistik berechnen; `reveal` = ausgeblendete Inhalte mitzählen.
pub fn compute(conn: &Connection, reveal: bool) -> Result<Stats> {
    let vis = |a: &str| format!("{} AND {}", crate::hidden::group_visible_sql(a, reveal), crate::nsfw::visible_sql(a));
    let mut s = Stats::default();

    // Dateien je Art
    let mut st = conn.prepare(&format!("SELECT f.kind, COUNT(*), COALESCE(SUM(f.size), 0) FROM files f WHERE {} GROUP BY f.kind", vis("f")))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let c = Count { name: r.get(0)?, count: r.get(1)?, bytes: r.get(2)? };
        s.files += c.count;
        s.bytes += c.bytes;
        s.kinds.push(c);
    }
    s.kinds.sort_by(|a, b| b.bytes.cmp(&a.bytes));

    // Aufnahmen: Datum, Kamera, Größe und Ordner je Aufnahme
    let mut years: BTreeMap<String, Count> = BTreeMap::new();
    let mut months: BTreeMap<String, i64> = BTreeMap::new();
    let mut cameras: HashMap<String, i64> = HashMap::new();
    let mut lenses: HashMap<String, i64> = HashMap::new();
    let mut folders: HashMap<String, i64> = HashMap::new();
    let mut st = conn.prepare(&format!(
        "SELECT f.folder, MIN(f.taken), MAX(f.camera), SUM(f.size), MAX(f.lens) FROM files f WHERE {} GROUP BY f.folder, f.stem",
        vis("f")
    ))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (folder, taken, camera, size): (String, Option<String>, Option<String>, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        if let Some(l) = r.get::<_, Option<String>>(4)?.map(|l| l.trim().to_string()).filter(|l| !l.is_empty()) {
            *lenses.entry(l).or_default() += 1;
        }
        if let Some(m) = taken.as_deref().and_then(|t| month_of(t, false)) {
            *months.entry(m).or_default() += 1;
        }
        s.groups += 1;
        *folders.entry(folder).or_default() += 1;
        match taken.filter(|t| t.len() >= 4) {
            Some(t) => {
                let y = years.entry(t[..4].to_string()).or_insert_with(|| Count { name: t[..4].to_string(), ..Default::default() });
                y.count += 1;
                y.bytes += size;
                if s.first.as_ref().is_none_or(|f| &t < f) {
                    s.first = Some(t.clone());
                }
                if s.last.as_ref().is_none_or(|l| &t > l) {
                    s.last = Some(t);
                }
            }
            None => s.undated += 1,
        }
        if let Some(c) = camera.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()) {
            *cameras.entry(c).or_default() += 1;
        }
    }
    s.years = years.into_values().collect();
    s.months = months.into_iter().map(|(name, count)| Count { name, count, bytes: 0 }).collect();
    s.cameras = top(cameras);
    s.lenses = top(lenses);
    s.folders = folders.len() as i64;

    // Orte: Ereignisnamen der Ordner, gleiche Namen zusammengezählt; angezeigt wird die
    // Schreibweise mit den meisten Aufnahmen (stabil, unabhängig von der Reihenfolge)
    let mut places: HashMap<String, (i64, HashMap<String, i64>)> = HashMap::new();
    for (folder, n) in &folders {
        if let Some(e) = event_of(folder) {
            let p = places.entry(e.to_lowercase()).or_default();
            p.0 += n;
            *p.1.entry(e).or_default() += n;
        }
    }
    s.places = top(places.into_values().map(|(total, names)| {
        let name = names.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(n, _)| n).unwrap_or_default();
        (name, total)
    }));

    // Personen: bestätigte Gesichter sichtbarer Personen
    let pv = crate::hidden::person_visible_sql("p", reveal);
    let mut st = conn.prepare(&format!(
        "SELECT p.name, COUNT(DISTINCT fa.folder || char(0) || fa.stem) FROM faces fa JOIN persons p ON p.id = fa.person_id
         WHERE fa.state = 'confirmed' AND p.ignored = 0 AND {pv} AND {} GROUP BY p.id",
        vis("fa")
    ))?;
    let persons: Vec<(String, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    s.persons = persons.len() as i64;
    s.top_persons = top(persons);
    s.with_persons = conn
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM faces fa JOIN persons p ON p.id = fa.person_id
                 WHERE fa.state = 'confirmed' AND p.ignored = 0 AND {pv} AND {} GROUP BY fa.folder, fa.stem)",
                vis("fa")
            ),
            [],
            |r| r.get(0),
        )
        .context("Aufnahmen mit Personen zählen")?;

    // Stichwörter (nur Aufnahmen, die es noch gibt; Namen ausgeblendeter Personen nicht)
    let mut st = conn.prepare(&format!(
        "SELECT MIN(k.keyword), COUNT(DISTINCT k.folder || char(0) || k.stem) FROM keywords k
         WHERE EXISTS (SELECT 1 FROM files f WHERE f.folder = k.folder AND f.stem = k.stem) AND {} AND {}
         GROUP BY k.keyword COLLATE NOCASE",
        vis("k"),
        crate::hidden::keyword_visible_sql("k", reveal)
    ))?;
    let keywords: Vec<(String, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    s.keywords = top(keywords);

    // Bewertungen (nur Aufnahmen, die es noch gibt)
    let mut st = conn.prepare(&format!(
        "SELECT l.rating, l.pick, COUNT(*) FROM labels l
         WHERE EXISTS (SELECT 1 FROM files f WHERE f.folder = l.folder AND f.stem = l.stem) AND {}
         GROUP BY l.rating, l.pick",
        vis("l")
    ))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (rating, pick, n): (i64, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        if (1..=5).contains(&rating) {
            s.stars[rating as usize - 1] += n;
        }
        match pick {
            3 => s.picks += n,
            1 => s.rejects += n,
            _ => {}
        }
    }
    Ok(s)
}

/// Stand der Auswertungen (Tab „KI & Gesichter“): klassische Qualitätsmessung, KI-Bewertung
/// mit Szenen und Nacktheits-Wert, Gesichtersuche und Personen. Zählt wie [`compute`]: ohne
/// ausgeblendete Ordner, Alben und Personen (außer `reveal`), ohne NSFW-markierte Aufnahmen bei
/// „NSFW ausblenden“.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Analysis {
    /// Fotos, die Messung und KI untersuchen (JPG/PNG/RAW, keine Videos)
    pub photos: i64,
    /// davon mit aktueller klassischer Messung
    pub quality_done: i64,
    /// davon mit aktueller KI-Bewertung (Modell wie `ai_model`, Datei unverändert)
    pub ai_done: i64,
    /// KI-Wert vorhanden, aber veraltet (anderes Modell, Datei geändert, vorgemerkt)
    pub ai_outdated: i64,
    /// Aufnahmen je Szene (`name` = Schlüssel aus [`crate::quality_ai::SCENES`]), häufigste zuerst
    pub scenes: Vec<Count>,
    /// Aufnahmen mit aktuellem Nacktheits-Wert
    pub nude_done: i64,
    /// davon mit Wert ab [`NUDE_LIKELY`]
    pub nude_likely: i64,
    /// Aufnahmen, die die Gesichtersuche untersucht (wie `faces::scan_targets`)
    pub face_targets: i64,
    /// davon mit `face_model` untersucht (Datei unverändert)
    pub face_scanned: i64,
    /// Aufnahmen mit mindestens einem gezählten Gesicht (benannt, vorgeschlagen oder unbekannt)
    pub with_faces: i64,
    /// bestätigte Gesichter sichtbarer, nicht ignorierter Personen
    pub faces_named: i64,
    /// Gesichter mit offenem Vorschlag (innerhalb der Grenzen)
    pub faces_suggested: i64,
    /// Gesichter ohne Namen und ohne Vorschlag (innerhalb der Grenzen)
    pub faces_unknown: i64,
    /// offene Gesichter unter Mindestgröße/-sicherheit (`faces::Accept`)
    pub faces_small: i64,
    /// ignorierte Gesichter bzw. Gesichter ignorierter Personen
    pub faces_ignored: i64,
    /// sichtbare, nicht ignorierte Personen
    pub persons: i64,
    /// davon mit mindestens einem bestätigten Gesicht
    pub persons_with_faces: i64,
}

impl Analysis {
    /// Alle gefundenen Gesichter (Summe der Arten).
    pub fn faces_total(&self) -> i64 {
        self.faces_named + self.faces_suggested + self.faces_unknown + self.faces_small + self.faces_ignored
    }
}

/// Ab diesem Nacktheits-Wert (0–1) zählt ein Foto als „wahrscheinlich Nacktheit“ – wie die
/// Mitte des Filters „Nacktheit (KI)“.
pub const NUDE_LIKELY: f64 = 0.5;

/// Stand der Auswertungen berechnen. `ai_model`/`face_model`: aktuelle Modellkennungen
/// (`fotofaces::quality::MODEL_ID`, `fotofaces::MODEL_ID`); ältere Werte zählen als veraltet.
pub fn analysis(lib: &crate::library::Library, reveal: bool, ai_model: &str, face_model: &str) -> Result<Analysis> {
    let conn = &lib.conn;
    crate::quality::ensure_table(conn).context("Tabelle quality anlegen")?;
    crate::quality_ai::ensure_table(conn).context("Tabellen der KI-Bewertung anlegen")?;
    let accept = crate::faces::accept(lib);
    let vis = |a: &str| format!("{} AND {}", crate::hidden::group_visible_sql(a, reveal), crate::nsfw::visible_sql(a));
    let count = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<i64> { conn.query_row(sql, args, |r| r.get(0)).with_context(|| sql.to_string()) };
    let mut a = Analysis::default();

    // Fotos wie bei Messung und KI-Bewertung: je Aufnahme JPG/PNG/RAW, Aufnahmen mit Video nicht
    let photos = format!(
        "(SELECT DISTINCT x.folder, x.stem FROM files x WHERE x.kind IN ('jpeg', 'png', 'raw') AND {}
           AND NOT EXISTS (SELECT 1 FROM files v WHERE v.folder = x.folder AND v.stem = x.stem AND v.kind = 'video')) f",
        vis("x")
    );
    a.photos = count(&format!("SELECT COUNT(*) FROM {photos}"), &[])?;
    a.quality_done = count(
        &format!("SELECT COUNT(*) FROM {photos} WHERE EXISTS (SELECT 1 FROM quality q WHERE q.folder = f.folder AND q.stem = f.stem AND {})", crate::quality::current_sql("f")),
        &[],
    )?;
    a.ai_done = count(&format!("SELECT COUNT(*) FROM {photos} WHERE {}", crate::quality_ai::CURRENT), &[&ai_model])?;
    a.ai_outdated = count(
        &format!(
            "SELECT COUNT(*) FROM {photos} WHERE EXISTS (SELECT 1 FROM quality_ai qa WHERE qa.folder = f.folder AND qa.stem = f.stem AND qa.score IS NOT NULL) AND NOT {}",
            crate::quality_ai::CURRENT
        ),
        &[&ai_model],
    )?;
    let mut st = conn.prepare(&format!(
        "SELECT qa.scene, COUNT(*) FROM {photos} JOIN quality_ai qa ON qa.folder = f.folder AND qa.stem = f.stem WHERE qa.scene IS NOT NULL GROUP BY qa.scene"
    ))?;
    let scenes: Vec<(String, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    a.scenes = top(scenes);
    let nude = |extra: &str| format!("SELECT COUNT(*) FROM {photos} JOIN ai_nude nu ON nu.folder = f.folder AND nu.stem = f.stem WHERE nu.ver = ?1 {extra}");
    a.nude_done = count(&nude(""), &[&crate::quality_ai::NUDE_VER])?;
    a.nude_likely = count(&nude("AND nu.prob >= ?2"), &[&crate::quality_ai::NUDE_VER, &NUDE_LIKELY])?;

    // Gesichtersuche: je Aufnahme die Datei, die auch die Suche nimmt (JPG/PNG vor RAW vor HEIF;
    // nur HEIF wird nicht untersucht), erledigt bei gleichem Modell und unveränderter Datei
    let scanned: HashMap<String, (i64, String)> = {
        let mut st = conn.prepare("SELECT path, mtime, model FROM face_scans")?;
        st.query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), (r.get(1)?, r.get(2)?))))?.collect::<rusqlite::Result<_>>()?
    };
    let mut best: HashMap<(String, String), (u8, String, i64)> = HashMap::new();
    let mut st = conn.prepare(&format!("SELECT f.folder, f.stem, f.path, f.kind, f.mtime FROM files f WHERE f.kind IN ('jpeg', 'raw', 'heif', 'png') AND {}", vis("f")))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (folder, stem, path, kind, mtime): (String, String, String, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let rank = match kind.as_str() {
            "jpeg" | "png" => 2,
            "raw" => 1,
            _ => 0,
        };
        let e = best.entry((folder.to_lowercase(), stem.to_lowercase())).or_insert((rank, path.clone(), mtime));
        if rank > e.0 {
            *e = (rank, path, mtime);
        }
    }
    for (rank, path, mtime) in best.values() {
        if *rank == 0 {
            continue;
        }
        a.face_targets += 1;
        if scanned.get(&path.to_lowercase()).is_some_and(|(mt, m)| mt == mtime && m == face_model) {
            a.face_scanned += 1;
        }
    }

    // Gesichter nach Art; Gesichter ausgeblendeter Personen zählen nicht, ein Vorschlag auf eine
    // ausgeblendete Person zählt als unbekannt (wie in der Galerie)
    let pv = crate::hidden::person_visible_sql("p", reveal);
    let spv = crate::hidden::person_visible_sql("sp", reveal);
    let classified = format!(
        "SELECT fa.folder, fa.stem, fa.person_id,
            CASE WHEN fa.state = 'ignored' OR (fa.person_id IS NOT NULL AND p.ignored = 1) THEN 'ignored'
                 WHEN fa.state = 'confirmed' AND fa.person_id IS NOT NULL THEN 'named'
                 WHEN fa.person_id IS NULL AND fa.state IN ('new', 'suggested') AND NOT {acc} THEN 'small'
                 WHEN fa.state = 'suggested' AND sp.id IS NOT NULL AND {spv} THEN 'suggested'
                 ELSE 'unknown' END AS cat
         FROM faces fa LEFT JOIN persons p ON p.id = fa.person_id LEFT JOIN persons sp ON sp.id = fa.suggested_id
         WHERE {} AND (fa.person_id IS NULL OR {pv})",
        vis("fa"),
        acc = accept.sql("fa"),
    );
    let mut st = conn.prepare(&format!("SELECT cat, COUNT(*) FROM ({classified}) GROUP BY cat"))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (cat, n): (String, i64) = (r.get(0)?, r.get(1)?);
        match cat.as_str() {
            "named" => a.faces_named = n,
            "suggested" => a.faces_suggested = n,
            "small" => a.faces_small = n,
            "ignored" => a.faces_ignored = n,
            _ => a.faces_unknown += n,
        }
    }
    a.with_faces = count(&format!("SELECT COUNT(*) FROM (SELECT DISTINCT folder, stem FROM ({classified}) WHERE cat IN ('named', 'suggested', 'unknown'))"), &[])?;
    a.persons_with_faces = count(&format!("SELECT COUNT(DISTINCT person_id) FROM ({classified}) WHERE cat = 'named'"), &[])?;
    a.persons = count(&format!("SELECT COUNT(*) FROM persons p WHERE p.ignored = 0 AND {pv}"), &[])?;
    Ok(a)
}

/// Aufnahmen je Monat (`JJJJ-MM`, aufsteigend) für den Zeitstrahl der Suche – wie
/// [`Stats::months`], ohne den Rest der Statistik.
pub fn months(conn: &Connection, reveal: bool) -> Result<Vec<Count>> {
    let vis = format!("{} AND {}", crate::hidden::group_visible_sql("f", reveal), crate::nsfw::visible_sql("f"));
    let mut st = conn.prepare(&format!(
        "SELECT m, COUNT(*) FROM (SELECT substr(MIN(f.taken), 1, 7) AS m FROM files f WHERE f.taken IS NOT NULL AND {vis} GROUP BY f.folder, f.stem)
         WHERE length(m) = 7 GROUP BY m ORDER BY m"
    ))?;
    let rows = st.query_map([], |r| Ok(Count { name: r.get(0)?, count: r.get(1)?, bytes: 0 }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Aufnahmen je Tag (`JJJJ-MM-TT`, aufsteigend) – für den zoombaren Zeitstrahl der Suche,
/// der daraus Monate und Wochen bildet ([`months_from_days`], [`week_series`]).
pub fn days(conn: &Connection, reveal: bool) -> Result<Vec<Count>> {
    let vis = format!("{} AND {}", crate::hidden::group_visible_sql("f", reveal), crate::nsfw::visible_sql("f"));
    let mut st = conn.prepare(&format!(
        "SELECT d, COUNT(*) FROM (SELECT substr(MIN(f.taken), 1, 10) AS d FROM files f WHERE f.taken IS NOT NULL AND {vis} GROUP BY f.folder, f.stem)
         WHERE length(d) = 10 GROUP BY d ORDER BY d"
    ))?;
    let rows = st.query_map([], |r| Ok(Count { name: r.get(0)?, count: r.get(1)?, bytes: 0 }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Tageszählung zu Monaten (`JJJJ-MM`, aufsteigend) zusammengefasst.
pub fn months_from_days(days: &[Count]) -> Vec<Count> {
    let mut m: BTreeMap<&str, i64> = BTreeMap::new();
    for d in days {
        if let Some(k) = d.name.get(0..7) {
            *m.entry(k).or_default() += d.count;
        }
    }
    m.into_iter().map(|(k, count)| Count { name: k.to_string(), count, bytes: 0 }).collect()
}

/// Lückenlose Wochenreihe (Schlüssel: Montag der Woche, `JJJJ-MM-TT`) vom ersten bis zum
/// letzten Tag in `days`; Wochen ohne Aufnahmen mit 0.
pub fn week_series(days: &[Count]) -> Vec<(String, i64)> {
    use chrono::{Datelike, NaiveDate};
    let monday = |d: &str| -> Option<NaiveDate> {
        let d = NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
        d.checked_sub_days(chrono::Days::new(d.weekday().num_days_from_monday() as u64))
    };
    let mut counts: HashMap<NaiveDate, i64> = HashMap::new();
    for d in days {
        if let Some(m) = monday(&d.name) {
            *counts.entry(m).or_default() += d.count;
        }
    }
    let (Some(first), Some(last)) = (counts.keys().min().copied(), counts.keys().max().copied()) else {
        return Vec::new();
    };
    // höchstens 200 Jahre, falls ein Datum unsinnig ist
    let mut out = Vec::new();
    let mut w = first;
    while w <= last && out.len() < 53 * 200 {
        out.push((w.format("%Y-%m-%d").to_string(), counts.get(&w).copied().unwrap_or(0)));
        let Some(next) = w.checked_add_days(chrono::Days::new(7)) else { break };
        w = next;
    }
    out
}

/// Monat (`JJJJ-MM`) zu einem Datum (`2025`, `2025-12`, `2025-12-24`, ISO-Zeit): bei einem
/// Jahr allein Januar bzw. mit `end` Dezember. `None`, wenn kein Datum erkennbar ist.
pub fn month_of(date: &str, end: bool) -> Option<String> {
    let d = date.trim();
    let year = d.get(0..4).filter(|y| y.chars().all(|c| c.is_ascii_digit()))?;
    match d.get(4..5) {
        None => Some(format!("{year}-{}", if end { "12" } else { "01" })),
        Some("-") => {
            let m = d.get(5..7).filter(|m| m.chars().all(|c| c.is_ascii_digit()))?;
            (1..=12).contains(&m.parse::<u32>().ok()?).then(|| format!("{year}-{m}"))
        }
        _ => None,
    }
}

/// Lückenlose Monatsreihe vom ersten bis zum letzten Monat in `months` (aufsteigend sortiert);
/// Monate ohne Aufnahmen mit 0. Für die Balken des Zeitstrahls.
pub fn month_series(months: &[Count]) -> Vec<(String, i64)> {
    let parse = |m: &str| -> Option<i32> { Some(m.get(0..4)?.parse::<i32>().ok()? * 12 + m.get(5..7)?.parse::<i32>().ok()? - 1) };
    let (Some(first), Some(last)) = (months.first().and_then(|m| parse(&m.name)), months.last().and_then(|m| parse(&m.name))) else {
        return Vec::new();
    };
    let counts: HashMap<i32, i64> = months.iter().filter_map(|m| Some((parse(&m.name)?, m.count))).collect();
    // höchstens 200 Jahre, falls ein Datum unsinnig ist
    (first..=last.min(first + 12 * 200)).map(|i| (format!("{:04}-{:02}", i.div_euclid(12), i.rem_euclid(12) + 1), counts.get(&i).copied().unwrap_or(0))).collect()
}

/// Die häufigsten Einträge, absteigend (bei Gleichstand alphabetisch).
fn top(items: impl IntoIterator<Item = (String, i64)>) -> Vec<Count> {
    let mut v: Vec<Count> = items.into_iter().map(|(name, count)| Count { name, count, bytes: 0 }).collect();
    v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.truncate(TOP);
    v
}

/// Ereignis aus dem Ordnernamen: Text hinter einem Datum am Anfang
/// (`20130828_Hamburg`, `2024-06-22 Urlaub Kroatien`). Ordner ohne Datum vorn haben keins.
pub fn event_of(folder: &str) -> Option<String> {
    let name = folder.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next()?;
    let date_len = name.find(|c: char| !(c.is_ascii_digit() || c == '-' || c == '.')).unwrap_or(name.len());
    if name[..date_len].chars().filter(|c| c.is_ascii_digit()).count() < 6 {
        return None;
    }
    let rest = name[date_len..].trim_start_matches(['_', ' ', '-']).replace('_', " ");
    let rest = rest.trim();
    // nur ein Datum oder eine Uhrzeit dahinter (`20130828_1`) ist kein Ereignis
    (!rest.is_empty() && rest.chars().any(|c| c.is_alphabetic())).then(|| rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use std::path::Path;

    #[test]
    fn weeks_and_months_from_days() {
        let c = |d: &str, n: i64| Count { name: d.into(), count: n, bytes: 0 };
        // Mi 31.12.2025 und Sa 3.1.2026 liegen in derselben Woche (Montag 29.12.2025)
        let days = [c("2025-12-31", 2), c("2026-01-03", 1), c("2026-01-19", 4)];
        assert_eq!(
            week_series(&days),
            [("2025-12-29".to_string(), 3), ("2026-01-05".to_string(), 0), ("2026-01-12".to_string(), 0), ("2026-01-19".to_string(), 4)]
        );
        let m = months_from_days(&days);
        assert_eq!(m.iter().map(|m| (m.name.as_str(), m.count)).collect::<Vec<_>>(), [("2025-12", 2), ("2026-01", 5)]);
        assert!(week_series(&[c("kaputt", 1)]).is_empty());
    }

    #[test]
    fn events_from_folder_names() {
        assert_eq!(event_of(r"D:\Fotos\2013\08\20130828_Hamburg").as_deref(), Some("Hamburg"));
        assert_eq!(event_of(r"D:\Fotos\2024-06-22 Urlaub_Kroatien\").as_deref(), Some("Urlaub Kroatien"));
        assert_eq!(event_of(r"D:\Fotos\2013\08\20130828"), None);
        assert_eq!(event_of(r"D:\Fotos\2013\08\20130828_2"), None);
        assert_eq!(event_of(r"D:\Fotos\Grafik"), None);
        assert_eq!(event_of(r"D:\Fotos\2013"), None);
    }

    #[test]
    fn counts_groups_years_persons_places() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let c = &lib.conn;
        let files = [
            (r"D:\F\20130828_Hamburg\A.RAF", "raw", 30, Some("2013-08-28T10:00:00"), "X-T5"),
            (r"D:\F\20130828_Hamburg\A.JPG", "jpeg", 10, Some("2013-08-28T10:00:00"), "X-T5"),
            (r"D:\F\20130829_hamburg\B.JPG", "jpeg", 5, Some("2013-08-29T10:00:00"), "X-T5"),
            (r"D:\F\2024\C.JPG", "jpeg", 7, Some("2024-01-02T10:00:00"), "iPhone"),
            (r"D:\F\scans\D.PNG", "other", 1, None, ""),
            (r"D:\F\aus\E.JPG", "jpeg", 100, Some("2030-01-01T00:00:00"), "X-T5"),
        ];
        for (p, kind, size, taken, cam) in files {
            let path = Path::new(p);
            c.execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, ?2, ?3, '', ?4, ?5, 0, ?6, ?7)",
                rusqlite::params![p, path.parent().unwrap().to_string_lossy(), path.file_stem().unwrap().to_string_lossy(), kind, size, taken, cam],
            )
            .unwrap();
        }
        crate::hidden::test_marks::hide_folder(c, Path::new(r"D:\F\aus"));
        c.execute(&format!("UPDATE files SET lens = 'XF35' WHERE path = '{}'", r"D:\F\2024\C.JPG"), []).unwrap();
        for (folder, stem, kw) in [(r"D:\F\2024", "C", "Urlaub"), (r"D:\F\20130829_hamburg", "B", "urlaub"), (r"D:\F\aus", "E", "Urlaub"), (r"D:\F\gone", "X", "Urlaub")] {
            c.execute("INSERT INTO keywords (folder, stem, keyword) VALUES (?1, ?2, ?3)", rusqlite::params![folder, stem, kw]).unwrap();
        }
        c.execute("INSERT INTO persons (id, name, created) VALUES (1, 'Erika', ''), (2, 'Ben', '')", []).unwrap();
        for (folder, stem, pid) in [(r"D:\F\20130828_Hamburg", "A", 1), (r"D:\F\20130828_Hamburg", "A", 2), (r"D:\F\2024", "C", 1)] {
            c.execute(
                "INSERT INTO faces (path, folder, stem, x, y, w, h, person_id, state) VALUES ('', ?1, ?2, 0, 0, 1, 1, ?3, 'confirmed')",
                rusqlite::params![folder, stem, pid],
            )
            .unwrap();
        }
        c.execute(&format!("INSERT INTO labels (folder, stem, rating, pick) VALUES ('{}', 'A', 5, 3), ('{}', 'C', 2, 1)", r"D:\F\20130828_Hamburg", r"D:\F\2024"), []).unwrap();

        let s = compute(c, false).unwrap();
        assert_eq!((s.groups, s.files, s.bytes, s.folders), (4, 5, 53, 4));
        assert_eq!(s.kinds[0], Count { name: "raw".into(), count: 1, bytes: 30 });
        assert_eq!((s.first.as_deref(), s.last.as_deref(), s.undated), (Some("2013-08-28T10:00:00"), Some("2024-01-02T10:00:00"), 1));
        assert_eq!(s.years.iter().map(|y| (y.name.as_str(), y.count, y.bytes)).collect::<Vec<_>>(), [("2013", 2, 45), ("2024", 1, 7)]);
        assert_eq!((s.cameras[0].name.as_str(), s.cameras[0].count), ("X-T5", 2));
        assert_eq!((s.persons, s.with_persons), (2, 2));
        assert_eq!((s.top_persons[0].name.as_str(), s.top_persons[0].count), ("Erika", 2));
        // „Hamburg“ und „hamburg“ sind ein Ort
        assert_eq!(s.places.len(), 1);
        assert_eq!(s.places[0].count, 2);
        assert_eq!(s.places[0].name, "Hamburg", "Schreibweise mit den meisten Aufnahmen");
        assert_eq!((s.stars, s.picks, s.rejects), ([0, 1, 0, 0, 1], 1, 1));
        assert_eq!(s.months.iter().map(|m| (m.name.as_str(), m.count)).collect::<Vec<_>>(), [("2013-08", 2), ("2024-01", 1)]);
        assert_eq!(months(c, false).unwrap(), s.months);
        assert_eq!((s.lenses[0].name.as_str(), s.lenses[0].count), ("XF35", 1));
        assert_eq!(s.keywords.iter().map(|k| (k.name.as_str(), k.count)).collect::<Vec<_>>(), [("Urlaub", 2)], "Groß/klein zusammen, ohne ausgeblendeten Ordner");

        // mit `reveal` zählt der ausgeblendete Ordner mit
        let all = compute(c, true).unwrap();
        assert_eq!((all.groups, all.last.as_deref()), (5, Some("2030-01-01T00:00:00")));
    }

    #[test]
    fn months_and_series() {
        assert_eq!(month_of("2025", false).as_deref(), Some("2025-01"));
        assert_eq!(month_of("2025", true).as_deref(), Some("2025-12"));
        assert_eq!(month_of("2025-03", true).as_deref(), Some("2025-03"));
        assert_eq!(month_of("2025-03-24T10:00:00", false).as_deref(), Some("2025-03"));
        assert_eq!(month_of("2025-13", false), None);
        assert_eq!(month_of("abc", false), None);
        assert_eq!(month_of("", false), None);
        let c = |n: &str, k| Count { name: n.into(), count: k, bytes: 0 };
        let s = month_series(&[c("2024-11", 3), c("2025-02", 5)]);
        assert_eq!(s, [("2024-11".to_string(), 3), ("2024-12".into(), 0), ("2025-01".into(), 0), ("2025-02".into(), 5)]);
        assert!(month_series(&[]).is_empty());
    }

    #[test]
    fn analysis_counts_ai_quality_faces() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let c = &lib.conn;
        crate::quality::ensure_table(c).unwrap();
        crate::quality_ai::ensure_table(c).unwrap();
        for (p, kind) in [
            (r"D:\T\A.JPG", "jpeg"),
            (r"D:\T\A.RAF", "raw"),
            (r"D:\T\B.JPG", "jpeg"),
            (r"D:\T\C.HIF", "heif"),
            (r"D:\T\E.MOV", "video"),
            (r"D:\H\H.JPG", "jpeg"),
        ] {
            let path = Path::new(p);
            c.execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, ?3, '', ?4, 1, 0)",
                rusqlite::params![p, path.parent().unwrap().to_string_lossy(), path.file_stem().unwrap().to_string_lossy(), kind],
            )
            .unwrap();
        }
        crate::hidden::test_marks::hide_folder(c, Path::new(r"D:\H"));
        // Erika sichtbar, Geheim ausgeblendet, Ben ignoriert
        c.execute("INSERT INTO persons (id, name, created) VALUES (1, 'Erika', ''), (2, 'Geheim', ''), (3, 'Ben', '')", []).unwrap();
        crate::hidden::test_marks::hide_person(c, 2);
        c.execute("UPDATE persons SET ignored = 1 WHERE id = 3", []).unwrap();
        crate::faces::set_accept(&lib, crate::faces::Accept { min_size: 0.03, min_score: 0.0 }).unwrap();
        let face = |folder: &str, stem: &str, size: f64, person: Option<i64>, state: &str, suggested: Option<i64>| {
            c.execute(
                "INSERT INTO faces (path, folder, stem, x, y, w, h, score, person_id, state, suggested_id) VALUES ('', ?1, ?2, 0, 0, ?3, ?3, 0.9, ?4, ?5, ?6)",
                rusqlite::params![folder, stem, size, person, state, suggested],
            )
            .unwrap();
        };
        face(r"D:\T", "A", 0.2, Some(1), "confirmed", None);
        face(r"D:\T", "A", 0.2, None, "suggested", Some(1));
        face(r"D:\T", "A", 0.2, None, "new", None);
        face(r"D:\T", "A", 0.01, None, "new", None); // unter der Mindestgröße
        face(r"D:\T", "A", 0.2, None, "ignored", None);
        face(r"D:\T", "A", 0.2, Some(2), "confirmed", None); // ausgeblendete Person
        face(r"D:\T", "A", 0.2, None, "suggested", Some(2)); // Vorschlag auf ausgeblendete Person
        face(r"D:\T", "B", 0.2, Some(3), "confirmed", None); // ignorierte Person
        face(r"D:\H", "H", 0.2, Some(1), "confirmed", None); // ausgeblendeter Ordner
        // klassische Messung: A aktuell (6 nicht ignorierte Gesichter), B mit falscher Gesichterzahl
        for (folder, stem, path, faces) in [(r"D:\T", "A", r"D:\T\A.JPG", 6), (r"D:\T", "B", r"D:\T\B.JPG", 0), (r"D:\H", "H", r"D:\H\H.JPG", 1)] {
            c.execute(
                "INSERT INTO quality (folder, stem, path, mtime, version, faces) VALUES (?1, ?2, ?3, 0, ?4, ?5)",
                rusqlite::params![folder, stem, path, crate::quality::VERSION, faces],
            )
            .unwrap();
        }
        // KI: A aktuell, B mit altem Modell, H aktuell
        for (folder, stem, path, model, scene) in [(r"D:\T", "A", r"D:\T\A.JPG", "ai1", "landscape"), (r"D:\T", "B", r"D:\T\B.JPG", "alt", "city"), (r"D:\H", "H", r"D:\H\H.JPG", "ai1", "city")] {
            c.execute(
                "INSERT INTO quality_ai (folder, stem, path, mtime, model, score, scene) VALUES (?1, ?2, ?3, 0, ?4, 50, ?5)",
                rusqlite::params![folder, stem, path, model, scene],
            )
            .unwrap();
        }
        for (folder, stem, prob) in [(r"D:\T", "A", 0.9), (r"D:\T", "B", 0.1), (r"D:\H", "H", 0.9)] {
            c.execute("INSERT INTO ai_nude (folder, stem, prob, ver) VALUES (?1, ?2, ?3, ?4)", rusqlite::params![folder, stem, prob, crate::quality_ai::NUDE_VER]).unwrap();
        }
        // Gesichtersuche: A erledigt, B danach geändert (mtime), H erledigt
        c.execute("INSERT INTO face_scans (path, mtime, model) VALUES ('d:\\t\\a.jpg', 0, 'fm'), ('D:\\T\\B.JPG', 5, 'fm'), ('D:\\H\\H.JPG', 0, 'fm')", []).unwrap();

        let a = analysis(&lib, false, "ai1", "fm").unwrap();
        assert_eq!((a.photos, a.quality_done, a.ai_done, a.ai_outdated), (2, 1, 1, 1));
        assert_eq!(a.scenes.iter().map(|s| (s.name.as_str(), s.count)).collect::<Vec<_>>(), [("city", 1), ("landscape", 1)]);
        assert_eq!((a.nude_done, a.nude_likely), (2, 1));
        assert_eq!((a.face_targets, a.face_scanned), (2, 1), "nur HEIF wird nicht durchsucht");
        assert_eq!((a.faces_named, a.faces_suggested, a.faces_unknown, a.faces_small, a.faces_ignored), (1, 1, 2, 1, 2));
        assert_eq!((a.faces_total(), a.with_faces, a.persons, a.persons_with_faces), (7, 1, 1, 1));

        // mit `reveal`: ausgeblendeter Ordner und ausgeblendete Person zählen mit
        let r = analysis(&lib, true, "ai1", "fm").unwrap();
        assert_eq!((r.photos, r.quality_done, r.ai_done, r.nude_likely, r.face_targets, r.face_scanned), (3, 2, 2, 2, 3, 2));
        assert_eq!((r.faces_named, r.faces_suggested, r.faces_unknown), (3, 2, 1));
        assert_eq!((r.with_faces, r.persons, r.persons_with_faces), (2, 2, 2));
    }
}
