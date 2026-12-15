//! Filter (Suche über Bewertung, Stichwörter, Personen, Datum, Kamera …) und Alben.
//!
//! Alben fassen Aufnahmen nur zusammen, Dateien werden nie verschoben:
//! * **statisch** – feste Liste von Aufnahmen (`album_items`, Ordner + Dateiname ohne Endung)
//! * **dynamisch** – gespeicherter Filter ([`Query`] als JSON), Inhalt ergibt sich bei jedem Öffnen neu
//!
//! Die SQL-Bedingungen beziehen sich auf eine Zeile `f` der Tabelle `files` und einen
//! `LEFT JOIN labels l` auf dieselbe Aufnahme (siehe fotoLib `db::load_groups`).

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::tr;
use crate::xmp::{ColorLabel, Labels, Pick};

/// Schnellfilter nach Bewertung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LabelFilter {
    #[default]
    All,
    MinStars(u8),
    Picks,
    Rejects,
    Unflagged,
    ToDelete,
    Unrated,
}

impl LabelFilter {
    pub const CHOICES: [LabelFilter; 11] = [
        LabelFilter::All,
        LabelFilter::MinStars(1),
        LabelFilter::MinStars(2),
        LabelFilter::MinStars(3),
        LabelFilter::MinStars(4),
        LabelFilter::MinStars(5),
        LabelFilter::Picks,
        LabelFilter::Rejects,
        LabelFilter::Unflagged,
        LabelFilter::ToDelete,
        LabelFilter::Unrated,
    ];

    /// Bezeichnung in der Oberflächensprache.
    pub fn label(self) -> String {
        match self {
            LabelFilter::All => tr!("Alle").into(),
            LabelFilter::MinStars(n) => tr!("ab {n} ★", n),
            LabelFilter::Picks => "Picks".into(),
            LabelFilter::Rejects => "Rejects".into(),
            LabelFilter::Unflagged => tr!("ohne Flag").into(),
            LabelFilter::ToDelete => tr!("zu löschen").into(),
            LabelFilter::Unrated => tr!("unbewertet").into(),
        }
    }

    pub fn matches(self, l: &Labels) -> bool {
        match self {
            LabelFilter::All => true,
            LabelFilter::MinStars(n) => l.rating >= n,
            LabelFilter::Picks => l.pick == Pick::Accepted,
            LabelFilter::Rejects => l.pick == Pick::Rejected,
            LabelFilter::Unflagged => l.pick == Pick::None || l.pick == Pick::Pending,
            LabelFilter::ToDelete => l.to_delete,
            LabelFilter::Unrated => l.rating == 0 && l.pick == Pick::None && !l.to_delete,
        }
    }

    /// SQL-Bedingung auf `l` (fehlende Zeile = unbewertet).
    fn sql(self) -> Option<String> {
        let (r, p, d) = ("IFNULL(l.rating,0)", "IFNULL(l.pick,0)", "IFNULL(l.to_delete,0)");
        Some(match self {
            LabelFilter::All => return None,
            LabelFilter::MinStars(n) => format!("{r} >= {}", n.min(5)),
            LabelFilter::Picks => format!("{p} = 3"),
            LabelFilter::Rejects => format!("{p} = 1"),
            LabelFilter::Unflagged => format!("{p} IN (0, 2)"),
            LabelFilter::ToDelete => format!("{d} = 1"),
            LabelFilter::Unrated => format!("{r} = 0 AND {p} = 0 AND {d} = 0"),
        })
    }
}

/// Filter über die Aufnahmen. Leere Felder filtern nicht.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub labels: LabelFilter,
    /// Farbmarkierung (`Some(ColorLabel::None)` = ohne Farbe)
    pub color: Option<ColorLabel>,
    /// Diese Stichwörter müssen vorkommen – alle, mit `keywords_any` genügt eines
    pub keywords: Vec<String>,
    /// `keywords`: eines davon genügt (sonst alle)
    #[serde(skip_serializing_if = "is_false")]
    pub keywords_any: bool,
    /// Keines dieser Stichwörter darf vorkommen
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keywords_not: Vec<String>,
    /// Diese Personen müssen erkannt (bestätigt) oder als Stichwort vergeben sein – alle, mit
    /// `persons_any` genügt eine
    pub persons: Vec<String>,
    /// `persons`: eine davon genügt (sonst alle)
    #[serde(skip_serializing_if = "is_false")]
    pub persons_any: bool,
    /// Keine dieser Personen darf auf dem Foto sein
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub persons_not: Vec<String>,
    /// Ordner, Dateiname oder Stichwort enthält diesen Text
    pub text: String,
    /// Aufnahmedatum `JJJJ-MM-TT`, jeweils einschließlich
    pub date_from: String,
    pub date_to: String,
    /// Kamera bzw. Objektiv enthält diesen Text
    pub camera: String,
    pub lens: String,
    /// Nur Aufnahmen in diesem Ordner und seinen Unterordnern
    pub folder: String,
    /// Ein Ordner dieses Namens kommt irgendwo im Pfad vor (z. B. `2025`, auch `2025\12`;
    /// `*` = beliebige Zeichen innerhalb des Namens, z. B. `2025*`)
    pub path_part: String,
    /// Ereignis eines Datumsordners (`20251224_Weihnachten`) enthält diesen Text
    pub event: String,
    /// Nur Aufnahmen auf diesem Laufwerk (`Z:`) bzw. dieser Freigabe (`\\nas\fotos`)
    pub drive: String,
    /// Weitere Bedingungen auf Filterfelder (Aufnahmedaten, Bildqualität …), alle zugleich,
    /// siehe [`crate::filter`]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conds: Vec<crate::filter::Cond>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Gleiche Aufnahme wie die Zeile `f`.
const SAME: &str = "x.folder = f.folder AND x.stem = f.stem";

impl Query {
    /// Filtert außer der Bewertung nichts?
    pub fn is_empty_except_labels(&self) -> bool {
        Query { labels: LabelFilter::All, ..self.clone() } == Query::default()
    }

    pub fn is_empty(&self) -> bool {
        *self == Query::default()
    }

    /// Kurzbeschreibung für Titel und Listen (in der Oberflächensprache; auch im MCP, dort
    /// ist sie nur Erläuterung).
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.labels != LabelFilter::All {
            parts.push(self.labels.label());
        }
        match self.color {
            Some(ColorLabel::None) => parts.push(tr!("ohne Farbe").into()),
            Some(c) => parts.push(tr!("Farbe {color}", color = c.name_de())),
            None => {}
        }
        let or = format!(" {} ", tr!("oder"));
        let kws: Vec<String> = self.keywords.iter().map(|k| format!("#{k}")).collect();
        if self.keywords_any && kws.len() > 1 {
            parts.push(kws.join(&or));
        } else {
            parts.extend(kws);
        }
        let ps: Vec<String> = self.persons.iter().map(|p| format!("👤 {p}")).collect();
        if self.persons_any && ps.len() > 1 {
            parts.push(ps.join(&or));
        } else {
            parts.extend(ps);
        }
        for k in &self.keywords_not {
            parts.push(tr!("ohne {what}", what = format!("#{k}")));
        }
        for p in &self.persons_not {
            parts.push(tr!("ohne {what}", what = format!("👤 {p}")));
        }
        if !self.text.trim().is_empty() {
            parts.push(format!("„{}“", self.text.trim()));
        }
        match (self.date_from.trim(), self.date_to.trim()) {
            ("", "") => {}
            (a, "") => parts.push(tr!("ab {date}", date = a)),
            ("", b) => parts.push(tr!("bis {date}", date = b)),
            (a, b) => parts.push(format!("{a} – {b}")),
        }
        if !self.camera.trim().is_empty() {
            parts.push(self.camera.trim().to_string());
        }
        if !self.lens.trim().is_empty() {
            parts.push(self.lens.trim().to_string());
        }
        if !self.folder.trim().is_empty() {
            parts.push(tr!("in {folder}", folder = self.folder.trim()));
        }
        let part = path_part(&self.path_part);
        if !part.is_empty() {
            parts.push(format!("📁 {part}"));
        }
        if !self.event.trim().is_empty() {
            parts.push(tr!("Ereignis „{event}“", event = self.event.trim()));
        }
        let drive = normalize_drive(&self.drive);
        if !drive.is_empty() {
            parts.push(tr!("auf {drive}", drive));
        }
        parts.extend(crate::filter::describe_all(&self.conds));
        if parts.is_empty() { tr!("alle Fotos").into() } else { parts.join(" · ") }
    }

    /// SQL-Bedingung (mit `?`-Platzhaltern in Reihenfolge der Parameter).
    /// `with_labels`: Bewertung mitfiltern (sonst filtert der Aufrufer im Speicher).
    /// Bei eingeschaltetem „NSFW ausblenden“ ([`crate::nsfw`]) fallen markierte Aufnahmen weg.
    pub fn sql(&self, with_labels: bool) -> (String, Vec<String>) {
        self.sql_nsfw(with_labels, crate::nsfw::hidden())
    }

    /// Wie [`Query::sql`], NSFW-Ausblenden ausdrücklich angegeben.
    pub fn sql_nsfw(&self, with_labels: bool, hide_nsfw: bool) -> (String, Vec<String>) {
        let mut conds: Vec<String> = Vec::new();
        let mut args: Vec<String> = Vec::new();
        let kv = crate::hidden::keyword_visible("x");
        let pv = crate::hidden::person_visible("pe");
        if with_labels && let Some(c) = self.labels.sql() {
            conds.push(c);
        }
        if let Some(c) = self.color {
            conds.push(format!("IFNULL(l.color,0) = {}", c.to_i64()));
        }
        if hide_nsfw {
            conds.push(crate::nsfw::not_nsfw_sql("f"));
        }
        // Stichwörter und Personen: alle bzw. eines davon, dazu „ohne“
        let kw_cond = format!("EXISTS (SELECT 1 FROM keywords x WHERE {SAME} AND x.keyword = ? AND {kv})");
        let person_cond = format!(
            "(EXISTS (SELECT 1 FROM faces x JOIN persons pe ON pe.id = x.person_id
                      WHERE {SAME} AND x.state = 'confirmed' AND pe.name = ? AND {pv})
              OR EXISTS (SELECT 1 FROM keywords x WHERE {SAME} AND x.keyword = ? AND {kv}))"
        );
        let clean = |v: &[String]| -> Vec<String> { v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() };
        for (list, any, cond, per) in [(&self.keywords, self.keywords_any, &kw_cond, 1), (&self.persons, self.persons_any, &person_cond, 2)] {
            let items = clean(list);
            if items.is_empty() {
                continue;
            }
            for v in &items {
                args.extend(std::iter::repeat_n(v.clone(), per));
            }
            if any {
                conds.push(format!("({})", vec![cond.as_str(); items.len()].join(" OR ")));
            } else {
                conds.extend(std::iter::repeat_n(cond.clone(), items.len()));
            }
        }
        for (list, cond, per) in [(&self.keywords_not, &kw_cond, 1), (&self.persons_not, &person_cond, 2)] {
            for v in clean(list) {
                conds.push(format!("NOT {cond}"));
                args.extend(std::iter::repeat_n(v, per));
            }
        }
        let text = self.text.trim();
        if !text.is_empty() {
            // Ist der Suchtext übersetzt (Textmodell geladen), passt auch der Bildinhalt – außer
            // der Text ist genau eine Person oder ein Stichwort (dann ist das gemeint)
            let ai = if crate::semantic::lookup(text).is_some() {
                "\n                  OR (NOT EXISTS (SELECT 1 FROM persons WHERE name = ? COLLATE NOCASE)
                      AND NOT EXISTS (SELECT 1 FROM keywords WHERE keyword = ? COLLATE NOCASE)
                      AND ai_text_hit(f.folder, f.stem, ?))"
                    .to_string()
            } else {
                String::new()
            };
            conds.push(format!(
                "(f.folder LIKE ? ESCAPE '\\' OR f.stem LIKE ? ESCAPE '\\'
                  OR EXISTS (SELECT 1 FROM keywords x WHERE {SAME} AND x.keyword LIKE ? ESCAPE '\\' AND {kv}){ai})"
            ));
            let pat = like_pattern(text);
            args.extend([pat.clone(), pat.clone(), pat]);
            if !ai.is_empty() {
                args.extend([text.to_string(), text.to_string(), text.to_string()]);
            }
        }
        let from = self.date_from.trim();
        if !from.is_empty() {
            conds.push(format!("EXISTS (SELECT 1 FROM files x WHERE {SAME} AND substr(x.taken, 1, 10) >= ?)"));
            args.push(from.to_string());
        }
        // „bis 2026“ bzw. „bis 2026-05“ = bis zum Ende des Jahres/Monats
        let to = match self.date_to.trim() {
            t if t.len() == 4 => format!("{t}-12-31"),
            t if t.len() == 7 => format!("{t}-31"),
            t => t.to_string(),
        };
        let to = to.as_str();
        if !to.is_empty() {
            conds.push(format!("EXISTS (SELECT 1 FROM files x WHERE {SAME} AND x.taken IS NOT NULL AND substr(x.taken, 1, 10) <= ?)"));
            args.push(to.to_string());
        }
        for (col, v) in [("camera", &self.camera), ("lens", &self.lens)] {
            let v = v.trim();
            if !v.is_empty() {
                conds.push(format!("EXISTS (SELECT 1 FROM files x WHERE {SAME} AND x.{col} LIKE ? ESCAPE '\\')"));
                args.push(like_pattern(v));
            }
        }
        use crate::os::{SEP, SEP_STR};
        for root in [self.folder.trim().trim_end_matches(SEP).to_string(), normalize_drive(&self.drive)] {
            if !root.is_empty() {
                conds.push("(f.folder = ? OR f.folder LIKE ? ESCAPE '\\')".into());
                args.push(root.to_string());
                args.push(format!("{}{}%", escape_like(&root), escape_like(SEP_STR)));
            }
        }
        // Ordnernamen im Pfad: als ganze Pfadbestandteile, `\…\` drumherum
        let part = path_part(&self.path_part);
        if !part.is_empty() {
            conds.push(format!("lower('{SEP}' || f.folder || '{SEP}') GLOB ?"));
            args.push(format!("*{SEP}{}{SEP}*", glob_nocase(&part, true)));
        }
        // Ereignis: Text hinter einem Datumsordner `JJJJMMTT_…` (oder in dessen Unterordnern)
        let event = self.event.trim();
        if !event.is_empty() {
            conds.push(format!("lower('{SEP}' || f.folder) GLOB ?"));
            args.push(format!("*{SEP}{}[_ -]*{}*", "[0-9]".repeat(8), glob_nocase(event, false)));
        }
        conds.extend(crate::filter::sql_all(&self.conds, &mut args));
        if conds.is_empty() { ("1".into(), args) } else { (conds.join(" AND "), args) }
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn like_pattern(s: &str) -> String {
    format!("%{}%", escape_like(s))
}

/// Pfadbestandteil vereinheitlicht: `/` → `\`, ohne führende/abschließende Trenner.
fn path_part(s: &str) -> String {
    crate::os::native_seps(s.trim()).trim_matches(crate::os::SEP).trim().to_string()
}

/// Laufwerk vereinheitlicht: `z`, `z:`, `Z:\` → `Z:`; Freigaben (`\\nas\fotos\`) ohne Schluss-`\`.
pub fn normalize_drive(s: &str) -> String {
    let s = crate::os::native_seps(s.trim());
    let s = s.trim_end_matches(crate::os::SEP);
    let b = s.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphabetic() || b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        format!("{}:", s[..1].to_ascii_uppercase())
    } else {
        s.to_string()
    }
}

/// GLOB-Muster für einen Text, das zu `lower(spalte)` passt: SQLite senkt nur ASCII ab,
/// deshalb stehen andere Buchstaben mit Groß-/Kleinform als Klasse da (`[äÄ]`).
/// GLOB-Sonderzeichen gelten wörtlich, außer `*` bei `star` (beliebige Zeichen ohne `\`
/// lässt GLOB nicht zu – `*` darf also auch über Ordnergrenzen hinweg passen).
fn glob_nocase(s: &str, star: bool) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '*' if star => out.push('*'),
            '*' | '?' | '[' => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            c if c.is_ascii() => out.push(c.to_ascii_lowercase()),
            c => {
                let (lo, up): (String, String) = (c.to_lowercase().collect(), c.to_uppercase().collect());
                if lo != up && lo.chars().count() == 1 && up.chars().count() == 1 {
                    out.push_str(&format!("[{lo}{up}]"));
                } else {
                    out.push(c);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Alben
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumKind {
    Static,
    Dynamic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Album {
    pub id: i64,
    pub name: String,
    pub kind: AlbumKind,
    /// Dynamisch: gespeicherter Filter
    pub query: Query,
    /// Statisch: Anzahl Aufnahmen
    pub items: i64,
    /// Ausgeblendet (siehe [`crate::hidden`])
    pub hidden: bool,
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn list(conn: &Connection) -> Result<Vec<Album>> {
    let mut st = conn.prepare(
        "SELECT a.id, a.name, a.kind, a.query, (SELECT COUNT(*) FROM album_items i WHERE i.album_id = a.id), a.secret
         FROM albums a ORDER BY a.sort, a.name COLLATE NOCASE",
    )?;
    let rows = st.query_map([], |r| {
        let kind: String = r.get(2)?;
        let q: String = r.get(3)?;
        Ok(Album {
            id: r.get(0)?,
            name: r.get(1)?,
            kind: if kind == "dynamic" { AlbumKind::Dynamic } else { AlbumKind::Static },
            query: serde_json::from_str(&q).unwrap_or_default(),
            items: r.get(4)?,
            hidden: r.get::<_, i64>(5)? != 0,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Album>> {
    Ok(list(conn)?.into_iter().find(|a| a.id == id))
}

pub fn create(conn: &Connection, name: &str, query: Option<&Query>) -> Result<i64> {
    let (kind, q) = match query {
        Some(q) => ("dynamic", serde_json::to_string(q)?),
        None => ("static", String::new()),
    };
    conn.execute("INSERT INTO albums (name, kind, query, created) VALUES (?1, ?2, ?3, ?4)", params![name.trim(), kind, q, now()])?;
    Ok(conn.last_insert_rowid())
}

pub fn rename(conn: &Connection, id: i64, name: &str) -> Result<()> {
    conn.execute("UPDATE albums SET name = ?2 WHERE id = ?1", params![id, name.trim()])?;
    Ok(())
}

pub fn set_query(conn: &Connection, id: i64, q: &Query) -> Result<()> {
    conn.execute("UPDATE albums SET query = ?2 WHERE id = ?1 AND kind = 'dynamic'", params![id, serde_json::to_string(q)?])?;
    Ok(())
}

/// Löscht nur das Album (die Fotos bleiben, wo sie sind).
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM album_items WHERE album_id = ?1", [id])?;
    conn.execute("DELETE FROM albums WHERE id = ?1", [id])?;
    Ok(())
}

/// Fügt Aufnahmen (Ordner, Dateiname ohne Endung) einem statischen Album hinzu; gibt die Zahl neuer zurück.
pub fn add_items(conn: &Connection, id: i64, items: &[(String, String)]) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut n = 0;
    {
        let mut st = tx.prepare("INSERT OR IGNORE INTO album_items (album_id, folder, stem, added) VALUES (?1, ?2, ?3, ?4)")?;
        let now = now();
        for (folder, stem) in items {
            n += st.execute(params![id, folder, stem, now])?;
        }
    }
    tx.commit()?;
    Ok(n)
}

pub fn remove_items(conn: &Connection, id: i64, items: &[(String, String)]) -> Result<usize> {
    let tx = conn.unchecked_transaction()?;
    let mut n = 0;
    {
        let mut st = tx.prepare("DELETE FROM album_items WHERE album_id = ?1 AND folder = ?2 AND stem = ?3")?;
        for (folder, stem) in items {
            n += st.execute(params![id, folder, stem])?;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// Bedingung „Aufnahme `f` gehört zum statischen Album“ (ein Parameter: Album-ID).
pub const STATIC_MEMBER_SQL: &str = "EXISTS (SELECT 1 FROM album_items x WHERE x.album_id = ? AND x.folder = f.folder AND x.stem = f.stem)";

/// Namen bekannter (nicht ignorierter, nicht ausgeblendeter) Personen mit der Zahl ihrer Fotos,
/// häufigste zuerst – für die Auswahl im Filter.
pub fn person_names(conn: &Connection) -> Result<Vec<(String, i64)>> {
    // Anzahl sichtbarer Aufnahmen mit bestätigtem Gesicht; häufige Personen zuerst
    let mut st = conn.prepare(&format!(
        "SELECT p.name, (SELECT COUNT(DISTINCT f.folder || '|' || f.stem) FROM faces f
                         WHERE f.person_id = p.id AND f.state = 'confirmed' AND {} AND {}) AS n
         FROM persons p WHERE p.ignored = 0 AND {} ORDER BY n DESC, p.name COLLATE NOCASE",
        crate::hidden::visible_sql("f"),
        crate::nsfw::visible_sql("f"),
        crate::hidden::person_visible("p")
    ))?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use crate::meta::Meta;

    #[test]
    fn person_names_most_frequent_first() {
        let lib = Library::open(std::path::Path::new(":memory:")).unwrap();
        let anna = crate::faces::get_or_create_person(&lib, "Anna").unwrap();
        let bert = crate::faces::get_or_create_person(&lib, "bert").unwrap();
        crate::faces::get_or_create_person(&lib, "Carla").unwrap();
        // Bert auf zwei Aufnahmen (eine davon mit zwei Gesichtern), Anna auf einer
        for (stem, pid) in [("a", bert), ("a", bert), ("b", bert), ("c", anna)] {
            lib.conn
                .execute(
                    "INSERT INTO faces (path, folder, stem, x, y, w, h, score, state, person_id) VALUES ('C:\\p\\x.jpg', 'C:\\p', ?1, 0.1, 0.1, 0.2, 0.2, 0.9, 'confirmed', ?2)",
                    rusqlite::params![stem, pid],
                )
                .unwrap();
        }
        let names = person_names(&lib.conn).unwrap();
        assert_eq!(names, [("bert".to_string(), 2), ("Anna".to_string(), 1), ("Carla".to_string(), 0)]);
    }

    #[test]
    fn text_search_includes_image_content() {
        let dir = std::env::temp_dir().join(format!("fotocore-album-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(std::path::Path::new(":memory:")).unwrap();
        for n in ["A.JPG", "B.JPG", "C.JPG"] {
            let p = dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            lib.upsert_file(&p, &Meta::default(), n, None).unwrap();
        }
        let folder = dir.to_string_lossy().to_string();
        crate::keywords::store(&lib.conn, &folder, "C", &["Hanna".into()], 1).unwrap();
        // A zeigt „Sonnenuntergang“ (Vektor in Richtung 0), B etwas anderes, C hat keinen Vektor
        let mut sun = vec![0.0f32; crate::quality_ai::EMBED_DIM];
        sun[0] = 1.0;
        let mut other = vec![0.0f32; crate::quality_ai::EMBED_DIM];
        other[1] = 1.0;
        for (stem, v) in [("A", &sun), ("B", &other)] {
            lib.conn
                .execute("INSERT INTO ai_embedding (folder, stem, model, vec) VALUES (?1, ?2, 'test', ?3)", rusqlite::params![folder, stem, crate::quality_ai::encode_f16(v)])
                .unwrap();
        }
        crate::semantic::set_embedder(|_| anyhow::bail!("im Test nicht gebraucht"));
        crate::semantic::insert_for_test("Sonnenuntergang am See", &[(&folder, "A")]);
        crate::semantic::insert_for_test("hanna", &[(&folder, "A")]);
        let stems = |text: &str| -> Vec<String> {
            let (cond, args) = Query { text: text.into(), ..Query::default() }.sql(true);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems("sonnenuntergang  am see"), ["A"]);
        // genau ein Stichwort: nur das Stichwort, kein Bildinhalt
        assert_eq!(stems("Hanna"), ["C"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_and_albums() {
        let dir = std::env::temp_dir().join(format!("fotocore-album-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let photos = dir.join("2026").join("20261206_Markt");
        std::fs::create_dir_all(&photos).unwrap();
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        for (n, cam) in [("A.JPG", "X-T5"), ("A.RAF", "X-T5"), ("B.JPG", "iPhone"), ("C_x.JPG", "X-T5")] {
            let p = photos.join(n);
            std::fs::write(&p, b"x").unwrap();
            let meta = Meta { model: cam.into(), ..Meta::default() };
            lib.upsert_file(&p, &meta, n, None).unwrap();
        }
        let folder = photos.to_string_lossy().to_string();
        crate::keywords::store(&lib.conn, &folder, "A", &["Urlaub".into(), "Erika".into()], 1).unwrap();
        crate::keywords::store(&lib.conn, &folder, "B", &["Urlaub".into()], 1).unwrap();
        crate::rating::store(&lib.conn, &folder, "A", &Labels { rating: 4, pick: Pick::Accepted, to_delete: false }, 1).unwrap();

        let stems = |q: &Query, labels: bool| -> Vec<String> {
            let (cond, args) = q.sql(labels);
            let sql = format!(
                "SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem"
            );
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(stems(&Query::default(), true), ["A", "B", "C_x"]);
        assert_eq!(stems(&Query { keywords: vec!["urlaub".into()], ..Query::default() }, true), ["A", "B"]);
        assert_eq!(stems(&Query { persons: vec!["Erika".into()], ..Query::default() }, true), ["A"]);
        // „eine davon“ und „ohne“
        crate::keywords::store(&lib.conn, &folder, "C_x", &["Otto".into()], 1).unwrap();
        let two = vec!["Erika".to_string(), "Otto".to_string()];
        assert!(stems(&Query { persons: two.clone(), ..Query::default() }, true).is_empty());
        assert_eq!(stems(&Query { persons: two.clone(), persons_any: true, ..Query::default() }, true), ["A", "C_x"]);
        assert_eq!(stems(&Query { persons_not: vec!["Otto".into()], ..Query::default() }, true), ["A", "B"]);
        assert_eq!(stems(&Query { keywords: vec!["Urlaub".into()], keywords_not: vec!["Erika".into()], ..Query::default() }, true), ["B"]);
        assert_eq!(stems(&Query { keywords: two.clone(), keywords_any: true, ..Query::default() }, true), ["A", "C_x"]);
        assert_eq!(
            Query { persons: two, persons_any: true, keywords_not: vec!["Urlaub".into()], ..Query::default() }.describe(),
            "👤 Erika oder 👤 Otto · ohne #Urlaub"
        );
        crate::keywords::store(&lib.conn, &folder, "C_x", &[], 1).unwrap();
        assert_eq!(stems(&Query { labels: LabelFilter::MinStars(3), ..Query::default() }, true), ["A"]);
        assert_eq!(stems(&Query { labels: LabelFilter::MinStars(3), ..Query::default() }, false).len(), 3);
        assert_eq!(stems(&Query { labels: LabelFilter::Unrated, ..Query::default() }, true), ["B", "C_x"]);
        assert_eq!(stems(&Query { camera: "x-t".into(), ..Query::default() }, true), ["A", "C_x"]);
        assert_eq!(stems(&Query { date_to: "2000".into(), ..Query::default() }, true).len(), 0);
        // `_` ist im Text wörtlich gemeint, kein Platzhalter
        assert_eq!(stems(&Query { text: "_x".into(), ..Query::default() }, true), ["C_x"]);
        assert_eq!(stems(&Query { text: "markt".into(), ..Query::default() }, true), ["A", "B", "C_x"]);
        let parent = dir.join("2026").to_string_lossy().to_string();
        assert_eq!(stems(&Query { folder: parent.clone(), ..Query::default() }, true).len(), 3);
        assert_eq!(stems(&Query { folder: format!("{parent}x"), ..Query::default() }, true).len(), 0);
        // Farbe und NSFW
        crate::rating::store_color(&lib.conn, &folder, "B", ColorLabel::Red).unwrap();
        assert_eq!(stems(&Query { color: Some(ColorLabel::Red), ..Query::default() }, true), ["B"]);
        assert_eq!(stems(&Query { color: Some(ColorLabel::None), ..Query::default() }, true), ["A", "C_x"]);
        crate::rating::store_keyword(&lib.conn, &folder, "C_x", crate::nsfw::KEYWORD, true).unwrap();
        let nsfw_stems = |hide: bool| -> Vec<String> {
            let (cond, args) = Query::default().sql_nsfw(true, hide);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(nsfw_stems(true), ["A", "B"]);
        assert_eq!(nsfw_stems(false), ["A", "B", "C_x"]);
        assert_eq!(crate::nsfw::paths(&lib.conn).unwrap().len(), 1);
        crate::rating::store_keyword(&lib.conn, &folder, "C_x", crate::nsfw::KEYWORD, false).unwrap();

        // Alben
        let q = Query { keywords: vec!["Urlaub".into()], ..Query::default() };
        let dynamic = create(&lib.conn, "Urlaub", Some(&q)).unwrap();
        let fixed = create(&lib.conn, "Beste", None).unwrap();
        assert_eq!(add_items(&lib.conn, fixed, &[(folder.clone(), "A".into()), (folder.clone(), "C_x".into())]).unwrap(), 2);
        assert_eq!(add_items(&lib.conn, fixed, &[(folder.clone(), "A".into())]).unwrap(), 0);
        let albums = list(&lib.conn).unwrap();
        assert_eq!(albums.len(), 2);
        assert_eq!(get(&lib.conn, dynamic).unwrap().unwrap().query, q);
        assert_eq!(get(&lib.conn, fixed).unwrap().unwrap().items, 2);
        assert_eq!(remove_items(&lib.conn, fixed, &[(folder.clone(), "A".into())]).unwrap(), 1);
        rename(&lib.conn, fixed, "Allerbeste").unwrap();
        delete(&lib.conn, dynamic).unwrap();
        let albums = list(&lib.conn).unwrap();
        assert_eq!((albums.len(), albums[0].name.as_str(), albums[0].items), (1, "Allerbeste", 1));
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_event_and_drive() {
        let dir = std::env::temp_dir().join(format!("fotocore-album-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        // Dateien müssen nicht existieren: Pfade direkt in die Library
        let files = [
            (r"Z:\Fotos\2025\12\20251224_Weihnachten", "A"),
            (r"Z:\Fotos\2025\12\20251224_Weihnachten\RAW", "B"),
            (r"Z:\Fotos\2025\08\20250810_Urlaub Ötztal", "C"),
            (r"D:\Fotos\2024\12\20241224 Weihnachten bei Oma", "D"),
            (r"D:\Fotos\2024\12\20241231", "E"),
            (r"D:\Archiv\Weihnachten 2025", "F"),
            (r"\\nas\fotos\2025_x\20250101_Neujahr", "G"),
        ];
        for (folder, stem) in files {
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime) VALUES (?1, ?2, ?3, 'JPG', 'jpeg', 1, 0)",
                    params![format!("{folder}\\{stem}.JPG"), folder, stem],
                )
                .unwrap();
        }
        let stems = |q: Query| -> String {
            let (cond, args) = q.sql(true);
            let sql = format!("SELECT DISTINCT f.stem FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond} ORDER BY f.stem");
            let mut st = lib.conn.prepare(&sql).unwrap();
            st.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        let q = |path_part: &str, event: &str, drive: &str| Query {
            path_part: path_part.into(),
            event: event.into(),
            drive: drive.into(),
            ..Query::default()
        };
        // Ordner im Pfad: ganzer Name, nicht nur Teil davon („2025_x“, „Weihnachten 2025“ nicht)
        assert_eq!(stems(q("2025", "", "")), "ABC");
        assert_eq!(stems(q(r"\2025\12\", "", "")), "AB");
        assert_eq!(stems(q("2025/08", "", "")), "C");
        assert_eq!(stems(q("2025*", "", "")), "ABCG");
        assert_eq!(stems(q("raw", "", "")), "B");
        assert_eq!(stems(q("fotos", "", "")), "ABCDEG");
        // Ereignis: nur hinter Datumsordnern, Groß/klein egal (auch Umlaute), Unterordner zählen mit
        assert_eq!(stems(q("", "weihnachten", "")), "ABD");
        assert_eq!(stems(q("", "ötztal", "")), "C");
        assert_eq!(stems(q("", "OMA", "")), "D");
        assert_eq!(stems(q("", "12", "")), "");
        // GLOB-Sonderzeichen wörtlich
        assert_eq!(stems(q("", "*", "")), "");
        assert_eq!(stems(q("2025?", "", "")), "");
        // Laufwerk
        assert_eq!(stems(q("", "", "z")), "ABC");
        assert_eq!(stems(q("", "", "z:\\")), "ABC");
        assert_eq!(stems(q("", "", "Y:")), "");
        assert_eq!(stems(q("", "", r"\\NAS\fotos\")), "G");
        // kombiniert (UND)
        assert_eq!(stems(q("2025", "Weihnachten", "Z:")), "AB");
        assert_eq!(stems(q("", "Weihnachten", "D:")), "D");
        assert_eq!(stems(Query { date_to: "2000".into(), ..q("", "Weihnachten", "") }), "");

        // Beschreibung und Speicherformat
        let full = q(" 2025\\ ", "Weihnachten", "z");
        assert_eq!(full.describe(), "📁 2025 · Ereignis „Weihnachten“ · auf Z:");
        let id = create(&lib.conn, "Weihnachten 2025", Some(&full)).unwrap();
        assert_eq!(get(&lib.conn, id).unwrap().unwrap().query, full);
        // Alben aus früheren Versionen (ohne die neuen Felder) laden weiter
        let old: Query = serde_json::from_str(r#"{"labels":"All","keywords":["Urlaub"],"text":"","folder":"D:\\Fotos"}"#).unwrap();
        assert_eq!((old.keywords.len(), old.path_part.as_str(), old.event.as_str(), old.drive.as_str()), (1, "", "", ""));
        assert_eq!(normalize_drive("d"), "D:");
        assert_eq!(normalize_drive(r"\\nas\x\"), r"\\nas\x");
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
