//! Stichwort-Index: Stichwörter (und Bewertungen) aus den XMP-Sidecars in die Library übernehmen,
//! damit über die ganze Bibliothek gefiltert werden kann.
//!
//! Abgleich je Aufnahme über die mtime der neuesten Sidecar (`labels.kw_mtime` bzw.
//! `labels.xmp_mtime`); unveränderte Sidecars werden nicht gelesen.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use rusqlite::{params, Connection};

use crate::library::Library;
use crate::rating::newest_source;
use crate::xmp::{ColorLabel, Labels};

/// Ersetzt die Stichwörter einer Aufnahme und merkt sich die mtime der Sidecar.
pub fn store(conn: &Connection, folder: &str, stem: &str, keywords: &[String], xmp_mtime: i64) -> Result<()> {
    conn.execute("DELETE FROM keywords WHERE folder = ?1 AND stem = ?2", params![folder, stem])?;
    let mut st = conn.prepare_cached("INSERT OR IGNORE INTO keywords (folder, stem, keyword) VALUES (?1, ?2, ?3)")?;
    for k in keywords {
        st.execute(params![folder, stem, k])?;
    }
    conn.execute(
        "INSERT INTO labels (folder, stem, kw_mtime) VALUES (?1, ?2, ?3)
         ON CONFLICT(folder, stem) DO UPDATE SET kw_mtime = excluded.kw_mtime",
        params![folder, stem, xmp_mtime],
    )?;
    Ok(())
}

/// Stichwörter einer Aufnahme (ohne Namen ausgeblendeter Personen).
pub fn of_group(conn: &Connection, folder: &str, stem: &str) -> Result<Vec<String>> {
    of_group_with(conn, folder, stem, crate::hidden::revealed())
}

/// Wie [`of_group`]; `reveal` = Namen ausgeblendeter Personen mitliefern.
pub fn of_group_with(conn: &Connection, folder: &str, stem: &str, reveal: bool) -> Result<Vec<String>> {
    let mut st = conn.prepare_cached(&format!(
        "SELECT keyword FROM keywords k WHERE folder = ?1 AND stem = ?2 AND {} ORDER BY rowid",
        crate::hidden::keyword_visible_sql("k", reveal)
    ))?;
    let rows = st.query_map(params![folder, stem], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Alle Stichwörter mit Anzahl Aufnahmen, häufigste zuerst (für Vorschläge).
pub fn all(conn: &Connection) -> Result<Vec<(String, i64)>> {
    all_with(conn, crate::hidden::revealed())
}

/// Wie [`all`]; `reveal` = Stichwörter ausgeblendeter Aufnahmen mitzählen.
pub fn all_with(conn: &Connection, reveal: bool) -> Result<Vec<(String, i64)>> {
    let mut st = conn.prepare(&format!(
        "SELECT keyword, COUNT(*) AS n FROM keywords k WHERE {} AND {} GROUP BY keyword COLLATE NOCASE ORDER BY n DESC, keyword",
        crate::hidden::group_visible_sql("k", reveal),
        crate::hidden::keyword_visible_sql("k", reveal)
    ))?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Wie [`all_with`] für Vorschläge in der Oberfläche: bei `hide_nsfw` zählen als NSFW
/// markierte Aufnahmen nicht mit, und das Markierungs-Stichwort selbst fehlt.
pub fn all_for_suggestions(conn: &Connection, reveal: bool, hide_nsfw: bool) -> Result<Vec<(String, i64)>> {
    let nsfw = if hide_nsfw { crate::nsfw::not_nsfw_sql("k") } else { "1".into() };
    let mut st = conn.prepare(&format!(
        "SELECT keyword, COUNT(*) AS n FROM keywords k WHERE {} AND {} AND {nsfw} GROUP BY keyword COLLATE NOCASE ORDER BY n DESC, keyword",
        crate::hidden::group_visible_sql("k", reveal),
        crate::hidden::keyword_visible_sql("k", reveal)
    ))?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Wie viele zuletzt verwendete Stichwörter sich ein Programm merkt (gezeigt werden weniger;
/// so bleiben genug übrig, wenn einige gerade schon im Filter stehen).
pub const RECENT_KEEP: usize = 10;

/// Merkt sich `keyword` als zuletzt verwendet: vorne einreihen, Doppelte (ohne Groß-/
/// Kleinschreibung) entfernen, auf [`RECENT_KEEP`] kürzen.
pub fn remember_recent(recent: &mut Vec<String>, keyword: &str) {
    let k = keyword.trim();
    if k.is_empty() {
        return;
    }
    recent.retain(|r| !r.eq_ignore_ascii_case(k));
    recent.insert(0, k.to_string());
    recent.truncate(RECENT_KEEP);
}

/// Nimmt `keyword` aus den Vorschlägen: merkt es in `suppressed` (ohne Doppelte, Groß-/
/// Kleinschreibung egal) und streicht es aus `recent`. Die Fotos behalten das Stichwort.
pub fn suppress(suppressed: &mut Vec<String>, recent: &mut Vec<String>, keyword: &str) {
    let k = keyword.trim();
    if k.is_empty() {
        return;
    }
    recent.retain(|r| !r.trim().eq_ignore_ascii_case(k));
    if !suppressed.iter().any(|s| s.trim().eq_ignore_ascii_case(k)) {
        suppressed.push(k.to_string());
    }
}

/// Ist `keyword` aus den Vorschlägen genommen ([`suppress`])?
pub fn is_suppressed(suppressed: &[String], keyword: &str) -> bool {
    let k = keyword.trim();
    suppressed.iter().any(|s| s.trim().eq_ignore_ascii_case(k))
}

/// `all` ohne die aus den Vorschlägen genommenen Stichwörter.
pub fn without_suppressed(all: &[(String, i64)], suppressed: &[String]) -> Vec<(String, i64)> {
    all.iter().filter(|(k, _)| !is_suppressed(suppressed, k)).cloned().collect()
}

/// Abschnitte des Stichwort-Auswahlmenüs.
#[derive(Debug, Default, PartialEq)]
pub struct Sections {
    /// Zuletzt verwendet (nur solche, die es in `all` noch gibt), mit Anzahl
    pub recent: Vec<(String, i64)>,
    /// Ohne Suchtext: die häufigsten; mit Suchtext: alle Treffer nach Häufigkeit
    pub others: Vec<(String, i64)>,
}

/// Teilt die Stichwörter für das Auswahlmenü auf. `all` = nach Häufigkeit sortiert (wie
/// [`all_for_suggestions`]), `recent` = zuletzt verwendet (neueste zuerst), `typed` filtert
/// (Teilstring, ohne Groß-/Kleinschreibung), `taken` = schon gewählte fallen weg.
/// Ein Stichwort steht nie in beiden Abschnitten.
pub fn sections(all: &[(String, i64)], recent: &[String], typed: &str, taken: &[String], n_recent: usize, n_frequent: usize) -> Sections {
    let typed = typed.trim().to_lowercase();
    let fits = |k: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(k)) && (typed.is_empty() || k.to_lowercase().contains(&typed));
    let recent: Vec<(String, i64)> = recent
        .iter()
        .filter_map(|r| all.iter().find(|(k, _)| k.eq_ignore_ascii_case(r)))
        .filter(|(k, _)| fits(k))
        .take(n_recent)
        .cloned()
        .collect();
    let limit = if typed.is_empty() { n_frequent } else { 300 };
    let others = all
        .iter()
        .filter(|(k, _)| fits(k) && !recent.iter().any(|(r, _)| r.eq_ignore_ascii_case(k)))
        .take(limit)
        .cloned()
        .collect();
    Sections { recent, others }
}

/// Ergebnis des Einlesens einer Sidecar.
pub struct Read {
    pub mtime: i64,
    /// None = keine Sidecar vorhanden
    pub labels: Option<Labels>,
    /// Farbmarkierung (aus der neuesten XMP-Sidecar)
    pub color: ColorLabel,
    pub keywords: Vec<String>,
}

/// Liest Bewertung und Stichwörter aus der neuesten Sidecar (XMP oder Greycard-`.gcd`) einer Aufnahme.
pub fn read_group(folder: &Path, stem: &str, exts: &[String]) -> Result<Read> {
    let Some((p, mtime)) = newest_source(folder, stem, exts) else {
        return Ok(Read { mtime: 0, labels: None, color: ColorLabel::None, keywords: Vec::new() });
    };
    let (labels, mut color, keywords) = crate::rating::read_source_all(&p)?;
    if crate::greycard::is_gcd(&p) {
        color = crate::rating::read_color(folder, stem, exts);
    }
    Ok(Read { mtime, labels: Some(labels), color, keywords })
}

/// Gleicht die ganze Library ab. Gibt die Zahl aktualisierter Aufnahmen zurück.
/// `progress(geprüft, gesamt)`; `cancel` bricht ab (bisher Geschriebenes bleibt).
pub fn index_all(lib: &Library, cancel: &AtomicBool, mut progress: impl FnMut(usize, usize)) -> Result<usize> {
    struct Row {
        folder: String,
        stem: String,
        exts: Vec<String>,
        xmp_mtime: Option<i64>,
        kw_mtime: i64,
    }
    let rows: Vec<Row> = {
        // Ausgeblendete Ordner/Alben nicht lesen (evtl. nicht angesteckt)
        let mut st = lib.conn.prepare(&format!(
            "SELECT f.folder, f.stem, group_concat(f.ext, '|'), l.xmp_mtime, IFNULL(l.kw_mtime, -1)
             FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
             WHERE f.kind IN ('raw','jpeg','heif','png') AND {} GROUP BY f.folder, f.stem",
            crate::hidden::visible_sql("f")
        ))?;
        let it = st.query_map([], |r| {
            let exts: String = r.get(2)?;
            Ok(Row {
                folder: r.get(0)?,
                stem: r.get(1)?,
                exts: exts.split('|').map(str::to_string).collect(),
                xmp_mtime: r.get(3)?,
                kw_mtime: r.get(4)?,
            })
        })?;
        it.collect::<Result<_, _>>()?
    };
    let total = rows.len();
    let mut changed = 0;
    let mut pending: Vec<(String, String, Read, bool)> = Vec::new();
    let flush = |pending: &mut Vec<(String, String, Read, bool)>| -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        lib.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            for (folder, stem, r, labels_too) in pending.iter() {
                if *labels_too && let Some(l) = &r.labels {
                    crate::rating::store_with_color(&lib.conn, folder, stem, l, r.color, r.mtime)?;
                }
                store(&lib.conn, folder, stem, &r.keywords, r.mtime)?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => lib.conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = lib.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        pending.clear();
        Ok(())
    };
    for (i, row) in rows.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if i % 200 == 0 {
            progress(i, total);
        }
        let folder = PathBuf::from(&row.folder);
        let mt = newest_source(&folder, &row.stem, &row.exts).map_or(0, |(_, m)| m);
        if mt == row.kw_mtime {
            continue;
        }
        let r = match read_group(&folder, &row.stem, &row.exts) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("Sidecar {}\\{}: {e:#}", row.folder, row.stem);
                continue;
            }
        };
        // Bewertung nur übernehmen, wenn die Sidecar neuer ist als der letzte Abgleich
        // (eine gelöschte Sidecar löscht keine Bewertung, wie in fotoLib)
        let labels_too = r.labels.is_some() && row.xmp_mtime != Some(r.mtime);
        pending.push((row.folder, row.stem, r, labels_too));
        changed += 1;
        if pending.len() >= 100 {
            flush(&mut pending)?;
        }
    }
    flush(&mut pending)?;
    progress(total, total);
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Meta;
    use crate::xmp::Pick;

    #[test]
    fn index_reads_new_sidecars_once() {
        let dir = std::env::temp_dir().join(format!("fotocore-kw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        for n in ["A.JPG", "A.RAF", "B.JPG"] {
            std::fs::write(dir.join(n), b"x").unwrap();
            lib.upsert_file(&dir.join(n), &Meta::default(), n, None).unwrap();
        }
        let xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmp:Rating="3">
<dc:subject><rdf:Bag><rdf:li>Urlaub</rdf:li><rdf:li>Erika</rdf:li></rdf:Bag></dc:subject>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(dir.join("A.xmp"), xml).unwrap();
        let cancel = AtomicBool::new(false);
        // A mit Sidecar, B ohne (wird als abgeglichen vermerkt)
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 2);
        let folder = dir.to_string_lossy().to_string();
        assert_eq!(of_group(&lib.conn, &folder, "A").unwrap(), ["Urlaub", "Erika"]);
        let rating: i64 = lib.conn.query_row("SELECT rating FROM labels WHERE stem = 'A'", [], |r| r.get(0)).unwrap();
        assert_eq!(rating, 3);
        // zweiter Lauf: nichts zu tun (auch B ohne Sidecar nicht)
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 0);
        assert_eq!(all(&lib.conn).unwrap()[0].1, 1);

        // Sidecar ändert sich (fotoLib schreibt nur die Bewertung): Stichwörter bleiben erhalten
        crate::rating::write(&dir, "A", &["JPG".into(), "RAF".into()], &[], &Labels { rating: 5, pick: Pick::Accepted, to_delete: false }, false, None).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(dir.join("A.xmp")).unwrap().set_modified(later).unwrap();
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 1);
        assert_eq!(of_group(&lib.conn, &folder, "A").unwrap(), ["Urlaub", "Erika"]);
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Greycard ohne „Write XMP sidecars“: Bewertung und Stichwörter nur in `<datei>.gcd`
    /// (bzw. `.greycard/<datei>.gcd`). Die neueste Quelle gewinnt, XMP oder `.gcd`.
    #[test]
    fn index_reads_greycard_gcd() {
        let dir = std::env::temp_dir().join(format!("fotocore-kw-gcd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(crate::greycard::HIDDEN_FOLDER)).unwrap();
        let lib = Library::open(&dir.join("lib.sqlite")).unwrap();
        for n in ["A.RAF", "A.JPG", "B.RAF"] {
            std::fs::write(dir.join(n), b"x").unwrap();
            lib.upsert_file(&dir.join(n), &Meta::default(), n, None).unwrap();
        }
        let set_mtime = |p: &Path, secs: u64| {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
        };
        // A: ältere XMP von uns, neuere .gcd von Greycard
        let xmp = crate::xmp::merge(None, &Labels { rating: 2, pick: Pick::None, to_delete: false }, "2026-12-07T10:00:00+01:00").unwrap();
        std::fs::write(dir.join("A.xmp"), xmp).unwrap();
        set_mtime(&dir.join("A.xmp"), 1_765_000_000);
        std::fs::write(dir.join("A.RAF.gcd"), r#"{"version":3,"meta":{"rating":5,"flag":"reject","label":"red","keywords":["Urlaub","toDelete"]},"saved":1}"#).unwrap();
        set_mtime(&dir.join("A.RAF.gcd"), 1_765_000_100);
        // B: nur im versteckten Ordner
        let b = dir.join(crate::greycard::HIDDEN_FOLDER).join("B.RAF.gcd");
        std::fs::write(&b, r#"{"meta":{"rating":3,"flag":"pick","keywords":["Erika"]}}"#).unwrap();

        let cancel = AtomicBool::new(false);
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 2);
        let folder = dir.to_string_lossy().to_string();
        let labels = |stem: &str| -> (i64, i64, i64) {
            lib.conn.query_row("SELECT rating, pick, to_delete FROM labels WHERE stem = ?1", [stem], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
        };
        assert_eq!(labels("A"), (5, Pick::Rejected.to_i64(), 1));
        assert_eq!(of_group(&lib.conn, &folder, "A").unwrap(), ["Urlaub"]);
        assert_eq!(labels("B"), (3, Pick::Accepted.to_i64(), 0));
        assert_eq!(of_group(&lib.conn, &folder, "B").unwrap(), ["Erika"]);
        assert_eq!(crate::rating::read(&dir, "B", &["RAF".into()]).map(|l| l.rating), Some(3));
        // unverändert: nichts zu tun
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 0);
        // XMP wird wieder neuer (in fotoLib bewertet) → XMP gilt
        set_mtime(&dir.join("A.xmp"), 1_765_000_200);
        assert_eq!(index_all(&lib, &cancel, |_, _| {}).unwrap(), 1);
        assert_eq!(labels("A"), (2, Pick::None.to_i64(), 0));
        drop(lib);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggestions_recent_and_frequent() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let add = |stem: &str, kws: &[&str]| {
            let kws: Vec<String> = kws.iter().map(|k| k.to_string()).collect();
            store(&lib.conn, "C:\\F", stem, &kws, 1).unwrap();
        };
        add("A", &["Urlaub", "Hanna", "nsfw"]);
        add("B", &["Urlaub", "Berg"]);
        add("C", &["urlaub", "Berg", "See"]);
        let all = all_for_suggestions(&lib.conn, false, false).unwrap();
        // „urlaub“ zählt zu „Urlaub“ (Schreibweise wie in der Library)
        assert!(all[0].0.eq_ignore_ascii_case("urlaub") && all[0].1 == 3);
        assert!(all.iter().any(|(k, _)| k == "nsfw"));
        // NSFW ausblenden: Markierung fehlt, markierte Aufnahme zählt nicht mit
        let hidden = all_for_suggestions(&lib.conn, false, true).unwrap();
        assert!(!hidden.iter().any(|(k, _)| k == "nsfw" || k == "Hanna"));
        assert_eq!(hidden[0].1, 2);

        let mut recent = Vec::new();
        for k in ["See", "Gibt es nicht", "hanna", "SEE", " "] {
            remember_recent(&mut recent, k);
        }
        assert_eq!(recent, ["SEE", "hanna", "Gibt es nicht"]);
        for i in 0..20 {
            remember_recent(&mut recent, &format!("k{i}"));
        }
        assert_eq!(recent.len(), RECENT_KEEP);
        assert_eq!(recent[0], "k19");

        let recent = vec!["SEE".to_string(), "Gibt es nicht".into(), "hanna".into()];
        // ohne Suchtext: zuletzt (nur vorhandene, Schreibweise der Library), dann häufigste ohne Doppelte
        let s = sections(&all, &recent, "", &[], 3, 2);
        assert_eq!(s.recent, [("See".to_string(), 1), ("Hanna".to_string(), 1)]);
        assert_eq!(s.others.iter().map(|o| o.1).collect::<Vec<_>>(), [3, 2]);
        assert_eq!(s.others[1].0, "Berg");
        // schon gewählte fallen weg, Suchtext filtert beide Abschnitte
        let s = sections(&all, &recent, "", &["urlaub".into()], 1, 10);
        assert_eq!(s.recent, [("See".to_string(), 1)]);
        assert_eq!(s.others.first().map(|o| o.0.as_str()), Some("Berg"));
        let s = sections(&all, &recent, "  E ", &[], 3, 1);
        assert_eq!(s.recent, [("See".to_string(), 1)]);
        assert_eq!(s.others, [("Berg".to_string(), 2)]);
        // mit Suchtext gilt die Obergrenze der häufigsten nicht
        let s = sections(&all, &[], "a", &[], 3, 1);
        assert_eq!(s.others.len(), 2);
    }

    #[test]
    fn suppressed_suggestions() {
        let all = vec![("Urlaub".to_string(), 3), ("Berg".to_string(), 2), ("Tippfehlr".to_string(), 1)];
        let mut recent = vec!["tippfehlr".to_string(), "Berg".into()];
        let mut sup = Vec::new();
        suppress(&mut sup, &mut recent, " Tippfehlr ");
        suppress(&mut sup, &mut recent, "TIPPFEHLR");
        suppress(&mut sup, &mut recent, "  ");
        assert_eq!(sup, ["Tippfehlr"]);
        assert_eq!(recent, ["Berg"]);
        assert!(is_suppressed(&sup, "tippfehlr"));
        assert!(!is_suppressed(&sup, "Berg"));
        let left = without_suppressed(&all, &sup);
        assert_eq!(left.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["Urlaub", "Berg"]);
    }
}
