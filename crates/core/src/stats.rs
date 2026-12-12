//! Statistik über die Library: Umfang, Zeitraum, Kameras, Personen, Orte (Ereignisse) und
//! Bewertungen.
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
    /// häufigste Kameras (Aufnahmen)
    pub cameras: Vec<Count>,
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
    let mut cameras: HashMap<String, i64> = HashMap::new();
    let mut folders: HashMap<String, i64> = HashMap::new();
    let mut st = conn.prepare(&format!(
        "SELECT f.folder, MIN(f.taken), MAX(f.camera), SUM(f.size) FROM files f WHERE {} GROUP BY f.folder, f.stem",
        vis("f")
    ))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (folder, taken, camera, size): (String, Option<String>, Option<String>, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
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
    s.cameras = top(cameras);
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

        // mit `reveal` zählt der ausgeblendete Ordner mit
        let all = compute(c, true).unwrap();
        assert_eq!((all.groups, all.last.as_deref()), (5, Some("2030-01-01T00:00:00")));
    }
}
