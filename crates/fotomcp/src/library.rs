//! Gemeinsame MCP-Werkzeuge für die Foto-Library: suchen, Details, Bewertungen setzen,
//! Stichwörter/Personen/Ordner auflisten, Alben verwalten.
//!
//! Eine „Aufnahme“ ist `<ordner>\<stem>.*` (RAF + JPG + HIF …). Pfade dürfen auf jede Datei
//! der Aufnahme zeigen. Dateien werden nie verschoben oder gelöscht – Bewertungen landen in
//! den XMP-Sidecars (wie in fotoLib), Alben nur in der Library.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use fotocore::album::{self, AlbumKind, LabelFilter, Query};
use fotocore::library::Library;
use fotocore::xmp::{ColorLabel, Extra, Labels, Pick};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::{arg_bool, arg_i64, arg_str, arg_strings, need_str, Tool};

/// Aufnahmen der Library: Fotos und Videos (wie in fotoLib).
const PHOTO_KINDS: &str = "('raw','jpeg','heif','png','video')";
/// Nur Bilddateien (Hauptdatei einer Aufnahme, Filter `media: photos`).
const PICTURE_KINDS: [&str; 4] = ["jpeg", "raw", "heif", "png"];

/// Bedingung für `media` (photos/videos/all) auf Aufnahmen `f`.
fn media_cond(a: &Value) -> Result<Option<String>> {
    Ok(match arg_str(a, "media").map(str::to_ascii_lowercase).as_deref() {
        None | Some("all") => None,
        Some("video" | "videos") => Some("f.kind = 'video'".into()),
        Some("photo" | "photos") => Some("f.kind <> 'video'".into()),
        Some(o) => bail!("media: „{o}“ – erlaubt sind photos, videos, all"),
    })
}

/// Wird nach jeder Änderung aufgerufen (z. B. Oberfläche neu laden).
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

fn open(path: &Path) -> Result<Library> {
    Library::open(path)
}

/// Bedingung „Aufnahme sichtbar“: KI-Assistenten sehen ausgeblendete Ordner, Alben
/// und Personen nie (unabhängig von der Anzeige in fotoLib).
fn visible(a: &str) -> String {
    fotocore::hidden::group_visible_sql(a, false)
}

/// Fehler, wenn die Aufnahme ausgeblendet ist (wie nicht vorhanden).
fn ensure_visible(lib: &Library, folder: &str, stem: &str) -> Result<()> {
    let ok: bool = lib.conn.query_row(
        &format!("SELECT {} FROM (SELECT ?1 AS folder, ?2 AS stem) g", visible("g")),
        params![folder, stem],
        |r| r.get(0),
    )?;
    if !ok {
        bail!("„{folder}\\{stem}“ ist nicht in der Library");
    }
    Ok(())
}

/// Aufnahme zu einem Pfad: (Ordner, Stem) wie in der Library.
pub fn group_of(lib: &Library, path: &str) -> Result<(String, String)> {
    let found: Option<(String, String)> = lib
        .conn
        .query_row("SELECT folder, stem FROM files WHERE path = ?1", [path], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some(g) = found {
        ensure_visible(lib, &g.0, &g.1)?;
        return Ok(g);
    }
    // z. B. Sidecar oder Datei, die (noch) nicht in der Library ist
    let p = Path::new(path);
    let folder = p.parent().ok_or_else(|| anyhow!("„{path}“ ist kein Dateipfad"))?.to_string_lossy().to_string();
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let stem = name.split('.').next().unwrap_or("").to_string();
    let known: Option<(String, String)> = lib
        .conn
        .query_row("SELECT folder, stem FROM files WHERE folder = ?1 AND stem = ?2 LIMIT 1", params![folder, stem], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let g = known.ok_or_else(|| anyhow!("„{path}“ ist nicht in der Library"))?;
    ensure_visible(lib, &g.0, &g.1)?;
    Ok(g)
}

/// Aktuelle Speicherorte (nur lesen; geändert wird in fotoLib unter Einstellungen).
fn storage() -> Value {
    let mut m = serde_json::Map::new();
    for (key, label, dir, custom) in fotocore::paths::overview() {
        m.insert(key.into(), json!({ "label": label, "path": dir.to_string_lossy(), "custom": custom }));
    }
    m.insert("config".into(), json!({ "label": "Konfiguration (fest)", "path": fotocore::paths::app_dir().to_string_lossy(), "custom": false }));
    Value::Object(m)
}

fn pick_name(p: Pick) -> &'static str {
    match p {
        Pick::Accepted => "pick",
        Pick::Rejected => "reject",
        Pick::Pending => "pending",
        Pick::None => "none",
    }
}

/// Details einer Aufnahme.
pub fn photo_json(lib: &Library, folder: &str, stem: &str) -> Result<Value> {
    ensure_visible(lib, folder, stem)?;
    let mut st = lib.conn.prepare_cached(&format!(
        "SELECT path, kind, IFNULL(taken,''), camera, lens FROM files WHERE folder = ?1 AND stem = ?2 ORDER BY kind DESC, path"
    ))?;
    let rows: Vec<(String, String, String, String, String)> =
        st.query_map(params![folder, stem], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<Result<_, _>>()?;
    if rows.is_empty() {
        bail!("Aufnahme {folder}\\{stem} nicht gefunden");
    }
    // Hauptdatei: JPG, sonst die erste Bilddatei, sonst das Video
    let main = rows
        .iter()
        .find(|r| r.1 == "jpeg")
        .or_else(|| rows.iter().find(|r| PICTURE_KINDS.contains(&r.1.as_str())))
        .or_else(|| rows.iter().find(|r| r.1 == "video"))
        .unwrap_or(&rows[0]);
    let video = main.1 == "video";
    let taken = rows.iter().map(|r| r.2.as_str()).filter(|t| !t.is_empty()).min().unwrap_or("").to_string();
    let camera = rows.iter().map(|r| r.3.as_str()).find(|c| !c.is_empty()).unwrap_or("");
    let lens = rows.iter().map(|r| r.4.as_str()).find(|c| !c.is_empty()).unwrap_or("");
    let labels: Option<(i64, i64, i64, i64)> = lib
        .conn
        .query_row("SELECT rating, pick, to_delete, color FROM labels WHERE folder = ?1 AND stem = ?2", params![folder, stem], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let (rating, pick, del, color) = labels.unwrap_or((0, 0, 0, 0));
    let mut persons = lib.conn.prepare_cached(
        "SELECT DISTINCT p.name FROM faces x JOIN persons p ON p.id = x.person_id
         WHERE x.folder = ?1 AND x.stem = ?2 AND +x.state = 'confirmed' AND p.ignored = 0 AND p.secret = 0 ORDER BY p.name",
    )?;
    let persons: Vec<String> = persons.query_map(params![folder, stem], |r| r.get(0))?.collect::<Result<_, _>>()?;
    // Kopfdrehung des größten Gesichts (0 = Blick zur Kamera, 90 = Profil), falls bekannt
    let yaw: Option<f64> = lib
        .conn
        .query_row(
            "SELECT yaw FROM faces WHERE folder = ?1 AND stem = ?2 AND +state <> 'ignored' ORDER BY w * h DESC LIMIT 1",
            params![folder, stem],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let ai = fotocore::quality_ai::get(&lib.conn, folder, stem)?;
    let mut v = json!({
        "path": main.0,
        "media": if video { "video" } else { "photo" },
        "files": rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
        "folder": folder,
        "name": stem,
        "taken": taken.replace('T', " "),
        "camera": camera,
        "lens": lens,
        "rating": rating,
        "pick": pick_name(Pick::from_i64(pick)),
        "to_delete": del != 0,
        "color": ColorLabel::from_i64(color).key(),
        "keywords": fotocore::keywords::of_group_with(&lib.conn, folder, stem, false)?,
        "persons": persons,
    });
    if let Some(y) = yaw {
        v["head_yaw"] = json!(y.round());
    }
    // Fuji-Look (Bildeinstellungen der Kamera), Name aus der Sammlung von fujiSims
    if let Some((short, name)) = fotocore::exif_values::look_of(&lib.conn, folder, stem)? {
        v["fuji_look"] = json!({ "name": name, "settings": short });
    }
    // KI-Bewertung (0–1), sobald fotoLib sie berechnet hat
    if let Some(ai) = ai {
        v["ai_quality"] = json!((ai.quality * 100.0).round() / 100.0);
        v["ai_sharp"] = json!((ai.sharp * 100.0).round() / 100.0);
        if let Some(s) = ai.scene {
            v["scene"] = json!(s.label);
            v["scene_confidence"] = json!((s.conf as f64 * 100.0).round() / 100.0);
        }
    }
    Ok(v)
}

/// Album nach ID oder Name.
fn find_album(lib: &Library, a: &Value, key: &str) -> Result<album::Album> {
    let albums: Vec<album::Album> = album::list(&lib.conn)?.into_iter().filter(|x| !x.hidden).collect();
    if let Some(id) = arg_i64(a, key) {
        if let Some(x) = albums.iter().find(|x| x.id == id) {
            return Ok(x.clone());
        }
    }
    let name = need_str(a, key)?;
    albums.into_iter().find(|x| x.name.eq_ignore_ascii_case(name)).ok_or_else(|| anyhow!("Album „{name}“ gibt es nicht (list_albums zeigt alle)"))
}

/// Filter aus den Argumenten (gleiche Felder wie die Suche in fotoLib).
/// Zusätzliche SQL-Bedingungen, die `Query` nicht ausdrücken kann, kommen in `extra`.
pub fn query_from(a: &Value, extra: &mut Vec<String>) -> Result<Query> {
    let min_stars = arg_i64(a, "min_stars").map(|n| n.clamp(0, 5) as u8);
    let pick = arg_str(a, "pick").map(str::to_ascii_lowercase);
    let labels = match pick.as_deref() {
        Some("pick" | "picked") => LabelFilter::Picks,
        Some("reject" | "rejected") => LabelFilter::Rejects,
        Some("none" | "unflagged") => LabelFilter::Unflagged,
        Some(other) => bail!("pick: „{other}“ – erlaubt sind pick, reject, none"),
        None if arg_bool(a, "to_delete") == Some(true) => LabelFilter::ToDelete,
        None if arg_bool(a, "unrated") == Some(true) => LabelFilter::Unrated,
        None => min_stars.filter(|n| *n > 0).map_or(LabelFilter::All, LabelFilter::MinStars),
    };
    if !matches!(labels, LabelFilter::MinStars(_))
        && let Some(n) = min_stars.filter(|n| *n > 0)
    {
        extra.push(format!("IFNULL(l.rating,0) >= {n}"));
    }
    let text = arg_str(a, "text").unwrap_or("").to_string();
    // Freitextsuche über den Bildinhalt: Suchtext jetzt übersetzen (nur wo ein Textmodell
    // angemeldet ist, also im MCP von fotoLib), damit `Query::sql` den Bildinhalt mitnimmt
    fotocore::semantic::prepare_blocking(&text);
    let mode = |k: &str| -> Result<bool> {
        match arg_str(a, k) {
            None | Some("all") => Ok(false),
            Some("any") => Ok(true),
            Some(o) => bail!("{k}: „{o}“ – erlaubt sind all, any"),
        }
    };
    Ok(Query {
        labels,
        keywords: arg_strings(a, "keywords"),
        keywords_any: mode("keywords_mode")?,
        keywords_not: arg_strings(a, "exclude_keywords"),
        persons: arg_strings(a, "persons"),
        persons_any: mode("persons_mode")?,
        persons_not: arg_strings(a, "exclude_persons"),
        text,
        date_from: arg_str(a, "date_from").unwrap_or("").to_string(),
        date_to: arg_str(a, "date_to").unwrap_or("").to_string(),
        camera: arg_str(a, "camera").unwrap_or("").to_string(),
        lens: arg_str(a, "lens").unwrap_or("").to_string(),
        color: color_arg(a)?,
        folder: arg_str(a, "folder").unwrap_or("").to_string(),
        path_part: arg_str(a, "path_part").unwrap_or("").to_string(),
        event: arg_str(a, "event").unwrap_or("").to_string(),
        drive: arg_str(a, "drive").unwrap_or("").to_string(),
        conds: filters_arg(a)?,
    })
}

/// Argument `filters`: Bedingungen auf Filterfelder (`list_filter_fields`), z. B.
/// `[{"field":"aperture","min":1.4,"max":2.8}, {"field":"shutter","max":"1/250"}]`.
/// Grenzen dürfen Zahlen oder Texte wie „1/250“, „f/2.8“, „+0,7“ sein.
fn filters_arg(a: &Value) -> Result<Vec<fotocore::filter::Cond>> {
    use fotocore::filter::{Cond, Kind};
    let Some(list) = a.get("filters").filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or_else(|| anyhow!("filters: Liste von Bedingungen erwartet"))?;
    let mut out = Vec::new();
    for c in list {
        let key = c.get("field").and_then(Value::as_str).ok_or_else(|| anyhow!("filters: jede Bedingung braucht „field“"))?;
        let f = fotocore::filter::field(key).ok_or_else(|| anyhow!("filters: Feld „{key}“ gibt es nicht (list_filter_fields zeigt alle)"))?;
        let bound = |name: &str| -> Result<Option<f64>> {
            match c.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Number(n)) => Ok(n.as_f64()),
                Some(Value::String(s)) => f.parse(s).map(Some).ok_or_else(|| anyhow!("filters: {key}.{name} „{s}“ ist keine Zahl")),
                Some(v) => bail!("filters: {key}.{name} {v} ist keine Zahl"),
            }
        };
        let cond = match f.kind {
            Kind::Range { .. } => {
                let (min, max) = (bound("min")?, bound("max")?);
                if min.is_none() && max.is_none() {
                    bail!("filters: {key} braucht min und/oder max");
                }
                Cond::range(f.key, min, max)
            }
            Kind::Choice => {
                let values = match c.get("values").or_else(|| c.get("value")) {
                    Some(Value::String(s)) => vec![s.clone()],
                    Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                    _ => Vec::new(),
                };
                if values.iter().all(|v| v.trim().is_empty()) {
                    bail!("filters: {key} braucht values (list_filter_fields mit field zeigt vorhandene)");
                }
                Cond::one_of(f.key, values)
            }
            Kind::Bool { .. } => {
                let is = c.get("is").or_else(|| c.get("value")).and_then(Value::as_bool).ok_or_else(|| anyhow!("filters: {key} braucht is: true/false"))?;
                Cond::is(f.key, is)
            }
        };
        let not = c.get("not").and_then(Value::as_bool).unwrap_or(false);
        out.push(Cond { not, ..cond });
    }
    Ok(out)
}

/// Beschreibung eines Filterfelds für `list_filter_fields`.
fn field_json(lib: &Library, f: &fotocore::filter::Field, with_values: bool) -> Result<Value> {
    use fotocore::filter::Kind;
    let mut v = json!({ "field": f.key, "label": f.label, "group": f.group, "help": f.help });
    match f.kind {
        Kind::Range { .. } => {
            v["type"] = json!("range");
            if let Some((lo, hi)) = f.bounds(&lib.conn)? {
                v["min"] = json!(lo);
                v["max"] = json!(hi);
                v["range"] = json!(format!("{} – {}", f.format(lo), f.format(hi)));
            }
        }
        Kind::Choice => {
            v["type"] = json!("choice");
            let vals = f.choices(&lib.conn, if with_values { 200 } else { 10 })?;
            v["values"] = vals.into_iter().map(|(s, n)| json!({ "value": s, "files": n })).collect();
        }
        Kind::Bool { yes, no } => {
            v["type"] = json!("bool");
            v["true"] = json!(yes);
            v["false"] = json!(no);
        }
    }
    Ok(v)
}

/// Argument `color` (red, yellow, green, blue, purple, none; auch deutsch).
fn color_arg(a: &Value) -> Result<Option<ColorLabel>> {
    match arg_str(a, "color") {
        None => Ok(None),
        Some(s) => ColorLabel::parse(s).map(Some).ok_or_else(|| anyhow!("color: „{s}“ – erlaubt sind red, yellow, green, blue, purple, none")),
    }
}

pub fn search(lib: &Library, a: &Value) -> Result<Value> {
    let mut extra = Vec::new();
    let q = query_from(a, &mut extra)?;
    let (cond, mut args) = q.sql(true);
    let mut conds = vec![cond, visible("f")];
    conds.extend(extra);
    conds.extend(media_cond(a)?);
    if a.get("album").is_some_and(|v| !v.is_null()) {
        let al = find_album(lib, a, "album")?;
        match al.kind {
            AlbumKind::Static => {
                conds.push(album::STATIC_MEMBER_SQL.into());
                args.push(al.id.to_string());
            }
            AlbumKind::Dynamic => {
                let (c, aa) = al.query.sql(true);
                conds.push(c);
                args.extend(aa);
            }
        }
    }
    let limit = arg_i64(a, "limit").unwrap_or(50).clamp(1, 500);
    let offset = arg_i64(a, "offset").unwrap_or(0).max(0);
    let order = if arg_str(a, "sort") == Some("oldest") { "ASC" } else { "DESC" };
    let from = format!(
        "FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem
         WHERE f.kind IN {PHOTO_KINDS} AND {} GROUP BY f.folder, f.stem",
        conds.join(" AND ")
    );
    let total: i64 = lib.conn.query_row(&format!("SELECT COUNT(*) FROM (SELECT 1 {from})"), rusqlite::params_from_iter(&args), |r| r.get(0))?;
    let sql = format!("SELECT f.folder, f.stem, MIN(IFNULL(f.taken,'')) AS t {from} ORDER BY t {order}, f.stem LIMIT {limit} OFFSET {offset}");
    let mut st = lib.conn.prepare(&sql)?;
    let groups: Vec<(String, String)> = st.query_map(rusqlite::params_from_iter(&args), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let photos: Vec<Value> = groups.iter().map(|(f, s)| photo_json(lib, f, s)).collect::<Result<_>>()?;
    Ok(json!({
        "filter": q.describe(),
        "total": total,
        "offset": offset,
        "returned": photos.len(),
        "photos": photos,
    }))
}

/// Setzt Sterne/Pick/„zu löschen“ für Aufnahmen (XMP-Sidecars + Library).
pub fn set_labels(lib: &Library, a: &Value) -> Result<Value> {
    let paths = arg_strings(a, "paths");
    if paths.is_empty() {
        bail!("paths fehlt");
    }
    if paths.len() > 500 {
        bail!("höchstens 500 Fotos auf einmal");
    }
    let stars = arg_i64(a, "stars");
    if stars.is_some_and(|s| !(0..=5).contains(&s)) {
        bail!("stars muss 0 bis 5 sein");
    }
    let pick = match arg_str(a, "pick").map(str::to_ascii_lowercase).as_deref() {
        None => None,
        Some("pick" | "picked") => Some(Pick::Accepted),
        Some("reject" | "rejected") => Some(Pick::Rejected),
        Some("none" | "clear") => Some(Pick::None),
        Some(o) => bail!("pick: „{o}“ – erlaubt sind pick, reject, none"),
    };
    let del = arg_bool(a, "to_delete");
    let color = color_arg(a)?;
    // Stichwörter: erst entfernen, dann hinzufügen; `nsfw` ist ein gewöhnliches Stichwort
    let mut kw_ops: Vec<(String, bool)> = Vec::new();
    for (key, add) in [("remove_keywords", false), ("add_keywords", true)] {
        for k in arg_strings(a, key) {
            if k.eq_ignore_ascii_case(fotocore::xmp::TO_DELETE) {
                bail!("{key}: „{k}“ ist reserviert – dafür to_delete verwenden");
            }
            kw_ops.push((k, add));
        }
    }
    if let Some(n) = arg_bool(a, "nsfw") {
        kw_ops.push((fotocore::nsfw::KEYWORD.to_string(), n));
    }
    if stars.is_none() && pick.is_none() && del.is_none() && color.is_none() && kw_ops.is_empty() {
        bail!("Nichts zu tun: stars, pick, to_delete, color, add_keywords, remove_keywords oder nsfw angeben");
    }
    let embed = fotocore::rating::embed_jpeg_setting();
    let mut done = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Für die Aktivitäten (fotoLib, Reiter „Aktivität“): Stand davor je Aufnahme
    let mut states: Vec<fotocore::activity::PhotoState> = Vec::new();
    let mut items: Vec<fotocore::activity::Item> = Vec::new();
    let mut first: Option<(Labels, Labels)> = None;
    for p in &paths {
        let (folder, stem) = group_of(lib, p)?;
        if !seen.insert((folder.to_lowercase(), stem.to_lowercase())) {
            continue;
        }
        let mut st = lib.conn.prepare_cached("SELECT path, kind FROM files WHERE folder = ?1 AND stem = ?2")?;
        let files: Vec<(PathBuf, String)> = st.query_map(params![folder, stem], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?)))?.collect::<Result<_, _>>()?;
        let exts = fotocore::rating::extensions(&files.iter().map(|f| f.0.clone()).collect::<Vec<_>>());
        let jpegs: Vec<PathBuf> = files.iter().filter(|f| f.1 == "jpeg").map(|f| f.0.clone()).collect();
        let dir = PathBuf::from(&folder);
        let before: Labels = fotocore::rating::read(&dir, &stem, &exts).unwrap_or_default();
        let mut l = before;
        if let Some(s) = stars {
            l.rating = s as u8;
        }
        if let Some(p) = pick {
            l.pick = p;
        }
        if let Some(d) = del {
            l.to_delete = d;
        }
        let l = Labels::coupled(before, l);
        let extra = Extra { color, keywords: kw_ops.clone(), ..Default::default() };
        let color_before = fotocore::rating::read_color(&dir, &stem, &exts);
        let kw_before = fotocore::keywords::of_group_with(&lib.conn, &folder, &stem, true)?;
        fotocore::rating::write_with(&dir, &stem, &exts, &jpegs, &l, &extra, embed, Some(lib))?;
        let c = color.unwrap_or(color_before);
        let kw_after = fotocore::keywords::of_group_with(&lib.conn, &folder, &stem, true)?;
        if let Some(st) = fotocore::activity::PhotoState::diff(&dir, &stem, &exts, &jpegs, (before, l), (color_before, c), (&kw_before, &kw_after)) {
            first.get_or_insert((before, l));
            let shown = files.iter().find(|f| f.1 != "video").or(files.first()).map(|f| f.0.as_path());
            items.push(fotocore::activity::Item::new(&dir, &stem, shown));
            states.push(st);
        }
        let mut entry = json!({ "folder": folder, "name": stem, "rating": l.rating, "pick": pick_name(l.pick), "to_delete": l.to_delete, "color": c.key() });
        if !kw_ops.is_empty() {
            entry["keywords"] = json!(fotocore::keywords::of_group_with(&lib.conn, &folder, &stem, false)?);
        }
        done.push(entry);
    }
    if !states.is_empty() {
        use fotocore::activity::{self, Kind, Record, Undo};
        let n = states.len();
        let (kind, label) = match first {
            Some((b, a)) if b != a => (Kind::Rating, activity::describe_labels(b, a, n)),
            _ if !kw_ops.is_empty() => {
                let what = kw_ops.iter().map(|(k, add)| format!("{}{k}", if *add { "+" } else { "−" })).collect::<Vec<_>>().join(", ");
                (Kind::Keywords, activity::with_count(&what, n))
            }
            _ => (Kind::Color, activity::with_count(&format!("Farbe {}", color.map(|c| c.name_de()).unwrap_or_default()), n)),
        };
        let mut rec = Record::new(activity::ASSISTANT, kind, label);
        rec.items = items;
        rec.undo = Some(Undo::Photos { photos: states });
        activity::record_or_log(lib, &rec);
    }
    Ok(json!({ "updated": done.len(), "photos": done }))
}

/// Aufnahmen für `set_exif`: `paths` oder alle sichtbaren eines Ordners samt Unterordnern.
fn exif_targets(lib: &Library, a: &Value) -> Result<Vec<(String, String)>> {
    let paths = arg_strings(a, "paths");
    let folder = arg_str(a, "folder");
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    match (paths.is_empty(), folder) {
        (false, None) => {
            for p in &paths {
                let g = group_of(lib, p)?;
                if seen.insert((g.0.to_lowercase(), g.1.to_lowercase())) {
                    out.push(g);
                }
            }
        }
        (true, Some(f)) => {
            let f = f.trim_end_matches(['\\', '/']).to_string();
            // Ordner samt Unterordnern als Bereich `…\` bis `…]` (`]` folgt auf `\`)
            let mut st = lib.conn.prepare(&format!(
                "SELECT DISTINCT f.folder, f.stem FROM files f
                 WHERE (f.folder = ?1 COLLATE NOCASE OR (f.folder >= ?1 || '\\' COLLATE NOCASE AND f.folder < ?1 || ']' COLLATE NOCASE)) AND {}
                 ORDER BY f.folder, f.stem",
                visible("f")
            ))?;
            out = st.query_map([&f], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
            if out.is_empty() {
                bail!("Keine Fotos im Ordner „{f}“");
            }
        }
        _ => bail!("entweder paths oder folder angeben"),
    }
    if out.len() > 5000 {
        bail!("höchstens 5000 Aufnahmen auf einmal ({} gefunden)", out.len());
    }
    Ok(out)
}

/// Neue Aufnahmezeit nach `year`, `taken` oder `shift_minutes`; `None` = bleibt.
fn exif_new_taken(a: &Value, old: &str) -> Result<Option<String>> {
    if let Some(y) = arg_i64(a, "year") {
        if !(1800..=2200).contains(&y) {
            bail!("year muss zwischen 1800 und 2200 liegen");
        }
        return Ok(fotocore::xmp::with_year(old, y as i32));
    }
    if let Some(t) = arg_str(a, "taken") {
        let t = fotocore::xmp::norm_taken(&t.replace(' ', "T")).ok_or_else(|| anyhow!("taken: „{t}“ – erwartet JJJJ-MM-TT HH:MM[:SS]"))?;
        let y: i32 = t[..4].parse().unwrap_or(0);
        if !(1800..=2200).contains(&y) {
            bail!("taken: Jahr muss zwischen 1800 und 2200 liegen");
        }
        return Ok(Some(t));
    }
    if let Some(m) = arg_i64(a, "shift_minutes") {
        if m.abs() > 200 * 366 * 1440 {
            bail!("shift_minutes zu groß");
        }
        return Ok(fotocore::xmp::shifted(old, m));
    }
    Ok(None)
}

/// MCP `set_exif`: Aufnahmedatum, Kamera, Objektiv, Titel … in die XMP-Sidecars schreiben
/// (wie „EXIF-Daten ändern“ in fotoLib). Bilddateien bleiben unverändert.
pub fn set_exif(lib: &Library, a: &Value) -> Result<Value> {
    use fotocore::xmp::MetaField;
    let dates = ["year", "taken", "shift_minutes"].iter().filter(|k| a.get(**k).is_some_and(|v| !v.is_null())).count();
    if dates > 1 {
        bail!("nur eines von year, taken, shift_minutes angeben");
    }
    let mut fields: Vec<(MetaField, String)> = Vec::new();
    for (key, f) in [
        ("make", MetaField::Make),
        ("model", MetaField::Model),
        ("lens", MetaField::Lens),
        ("title", MetaField::Title),
        ("description", MetaField::Description),
        ("creator", MetaField::Creator),
        ("copyright", MetaField::Rights),
    ] {
        match a.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => fields.push((f, s.trim().to_string())),
            Some(_) => bail!("{key} muss Text sein (leer entfernt den Wert)"),
        }
    }
    if dates == 0 && fields.is_empty() {
        bail!("Nichts zu tun: year, taken, shift_minutes oder make, model, lens, title, description, creator, copyright angeben");
    }
    // Eingaben vorab prüfen, bevor etwas geschrieben wird
    exif_new_taken(a, "2000-01-01T00:00:00")?;
    let targets = exif_targets(lib, a)?;
    let embed = fotocore::rating::embed_jpeg_setting();
    let (mut changed, mut no_date) = (0, 0);
    let mut photos = Vec::new();
    for (folder, stem) in &targets {
        let mut st = lib.conn.prepare_cached("SELECT path, kind, IFNULL(taken, '') FROM files WHERE folder = ?1 AND stem = ?2")?;
        let files: Vec<(PathBuf, String, String)> =
            st.query_map(params![folder, stem], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let old = files.iter().map(|f| f.2.as_str()).filter(|t| !t.is_empty()).min().unwrap_or("").to_string();
        let taken = exif_new_taken(a, &old)?.filter(|t| *t != old);
        if dates > 0 && taken.is_none() && fotocore::xmp::norm_taken(&old).is_none() && arg_str(a, "taken").is_none() {
            no_date += 1;
        }
        let extra = Extra { taken, fields: fields.clone(), ..Default::default() };
        if extra.is_empty() {
            continue;
        }
        let exts = fotocore::rating::extensions(&files.iter().map(|f| f.0.clone()).collect::<Vec<_>>());
        let jpegs: Vec<PathBuf> = files.iter().filter(|f| f.1 == "jpeg").map(|f| f.0.clone()).collect();
        let dir = PathBuf::from(folder);
        let l: Labels = fotocore::rating::read(&dir, stem, &exts).unwrap_or_default();
        fotocore::rating::write_with(&dir, stem, &exts, &jpegs, &l, &extra, embed, Some(lib))?;
        changed += 1;
        if photos.len() < 50 {
            let p = photo_json(lib, folder, stem)?;
            let meta = fotocore::rating::sidecar_meta(&dir, stem, &exts).map(|(_, m)| m).unwrap_or_default();
            photos.push(json!({
                "path": p["path"], "taken": p["taken"], "camera": p["camera"], "lens": p["lens"],
                "title": meta.title, "description": meta.description, "creator": meta.creator, "copyright": meta.rights,
            }));
        }
    }
    Ok(json!({ "updated": changed, "without_date_unchanged": no_date, "photos": photos }))
}

fn photo_schema_props() -> Value {
    json!({
        "text": { "type": "string", "description": "Text in Ordnername, Dateiname oder Stichwort; in fotoLib (mit KI-Bewertung) zusätzlich Fotos, deren Bildinhalt zum Text passt, z. B. „dog on the beach“ (englisch trifft am besten). Ist der Text genau ein Stichwort oder eine Person, zählt nur das." },
        "keywords": { "type": "array", "items": { "type": "string" }, "description": "Diese Stichwörter müssen vorkommen (alle, mit keywords_mode=any eines davon)" },
        "keywords_mode": { "type": "string", "enum": ["all", "any"], "description": "keywords: all = alle (Standard), any = mindestens eines" },
        "exclude_keywords": { "type": "array", "items": { "type": "string" }, "description": "Keines dieser Stichwörter darf vorkommen" },
        "persons": { "type": "array", "items": { "type": "string" }, "description": "Diese Personen müssen erkannt oder als Stichwort vergeben sein (alle, mit persons_mode=any eine davon)" },
        "persons_mode": { "type": "string", "enum": ["all", "any"], "description": "persons: all = alle (Standard), any = mindestens eine" },
        "exclude_persons": { "type": "array", "items": { "type": "string" }, "description": "Keine dieser Personen darf auf dem Foto sein" },
        "min_stars": { "type": "integer", "minimum": 0, "maximum": 5 },
        "pick": { "type": "string", "enum": ["pick", "reject", "none"], "description": "Markierung: ausgewählt, abgelehnt oder ohne" },
        "to_delete": { "type": "boolean", "description": "Nur zum Löschen vorgemerkte" },
        "unrated": { "type": "boolean", "description": "Nur ganz unbewertete" },
        "color": { "type": "string", "enum": ["red", "yellow", "green", "blue", "purple", "none"], "description": "Farbmarkierung (none = ohne Farbe)" },
        "date_from": { "type": "string", "description": "Aufnahmedatum ab JJJJ-MM-TT (auch JJJJ oder JJJJ-MM)" },
        "date_to": { "type": "string", "description": "Aufnahmedatum bis JJJJ-MM-TT (auch JJJJ oder JJJJ-MM)" },
        "camera": { "type": "string", "description": "Kamera enthält" },
        "lens": { "type": "string", "description": "Objektiv enthält" },
        "folder": { "type": "string", "description": "Nur in diesem Ordner und seinen Unterordnern" },
        "path_part": { "type": "string", "description": "Ein Ordner dieses Namens kommt irgendwo im Pfad vor, z. B. 2025 oder 2025/12 (* = beliebige Zeichen im Namen)" },
        "event": { "type": "string", "description": "Ereignis eines Datumsordners (JJJJMMTT_Ereignis) enthält diesen Text, z. B. Weihnachten" },
        "drive": { "type": "string", "description": "Nur auf diesem Laufwerk (Z:) bzw. dieser Netzwerkfreigabe" },
        "filters": {
            "type": "array",
            "description": "Weitere Bedingungen auf Aufnahmedaten und Bildqualität (alle zugleich). Felder und Werte: list_filter_fields. Zahlenbereich: {field, min, max} (Grenzen einschließlich, auch \"1/250\" oder \"f/2.8\"), Auswahl: {field, values: [...]}, Ja/Nein: {field, is: true}. Auswahl heißt „einer dieser Werte“ (z. B. zwei Objektive). not: true kehrt eine Bedingung um (z. B. nicht dieses Objektiv; Aufnahmen ohne Wert passen dann auch). Beispiel: [{\"field\":\"aperture\",\"max\":2.8},{\"field\":\"lens\",\"values\":[\"XF56mmF1.2 R\"],\"not\":true}]",
            "items": { "type": "object", "properties": {
                "field": { "type": "string" },
                "min": { "type": ["number", "string"] },
                "max": { "type": ["number", "string"] },
                "values": { "type": "array", "items": { "type": "string" } },
                "is": { "type": "boolean" },
                "not": { "type": "boolean" },
            }, "required": ["field"] },
        },
    })
}

/// Alle Library-Werkzeuge. `lib_path` = Library-Datei, `changed` wird nach Änderungen aufgerufen.
pub fn tools(lib_path: PathBuf, changed: OnChange) -> Vec<Tool> {
    let p = Arc::new(lib_path);
    let mut v = Vec::new();

    let lp = p.clone();
    let mut props = photo_schema_props();
    props["album"] = json!({ "type": ["string", "integer"], "description": "Nur Fotos dieses Albums (Name oder ID)" });
    props["media"] = json!({ "type": "string", "enum": ["all", "photos", "videos"], "default": "all", "description": "Nur Fotos oder nur Videos" });
    props["sort"] = json!({ "type": "string", "enum": ["newest", "oldest"] });
    props["limit"] = json!({ "type": "integer", "minimum": 1, "maximum": 500, "default": 50 });
    props["offset"] = json!({ "type": "integer", "minimum": 0 });
    v.push(Tool::new(
        "search_photos",
        "Fotos und Videos der Library suchen und filtern (Bewertung, Stichwörter, Personen, Datum, Kamera, Objektiv, Ordner, Album, nur Fotos/Videos, dazu `filters` auf Aufnahmedaten wie Blende, Belichtungszeit, ISO, Brennweite, Blitz und Bildqualität). Liefert je Aufnahme Pfad, Art (photo/video), Dateien, Datum, Bewertung, Stichwörter und Personen.",
        json!({ "type": "object", "properties": props }),
        true,
        move |a| search(&open(&lp)?, a),
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "get_photo",
        "Details einer Aufnahme (Foto oder Video; beliebige Datei der Aufnahme als Pfad): Art, Dateien, Datum, Kamera, Objektiv, Bewertung, Stichwörter, Personen, bei Videos die Dauer; falls berechnet die KI-Bewertung ai_quality und ai_sharp (0–1) sowie die KI-Szene (scene, scene_confidence 0–1); head_yaw = Kopfdrehung des größten Gesichts in Grad (0 = Blick zur Kamera, 90 = Profil, grob geschätzt), falls bekannt; fuji_look = Bildeinstellungen einer Fujifilm-Kamera (settings) und, falls vergeben, der Name des Looks (name).",
        json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let (f, s) = group_of(&lib, need_str(a, "path")?)?;
            let mut v = photo_json(&lib, &f, &s)?;
            // Dauer nur hier (Windows-Shell, zu teuer für Suchergebnisse)
            if v["media"] == "video"
                && let Some(p) = v["path"].as_str()
                && let Some(d) = fotocore::video::info(Path::new(p)).duration
            {
                v["duration_s"] = json!(d.round() as i64);
                v["duration"] = json!(fotocore::video::fmt_duration(d));
            }
            Ok(v)
        },
    ));

    let lp = p.clone();
    let ch = changed.clone();
    v.push(Tool::new(
        "set_rating",
        "Bewertung setzen: Sterne (0–5), Markierung (pick/reject/none), Farbmarkierung (red/yellow/green/blue/purple/none), „zum Löschen vormerken“, Stichwörter hinzufügen/entfernen und NSFW-Markierung (Stichwort nsfw). Schreibt in die XMP-Sidecars (Lightroom, digiKam, LightCraft lesen sie) – es werden keine Dateien gelöscht.",
        json!({ "type": "object", "properties": {
            "paths": { "type": "array", "items": { "type": "string" }, "description": "Dateien der Aufnahmen (je eine reicht)" },
            "stars": { "type": "integer", "minimum": 0, "maximum": 5 },
            "pick": { "type": "string", "enum": ["pick", "reject", "none"] },
            "to_delete": { "type": "boolean", "description": "Zum Löschen vormerken (setzt auch Reject); ein Pick oder pick=none hebt die Vormerkung auf" },
            "color": { "type": "string", "enum": ["red", "yellow", "green", "blue", "purple", "none"], "description": "Farbmarkierung wie in Lightroom (xmp:Label); none entfernt sie" },
            "add_keywords": { "type": "array", "items": { "type": "string" }, "description": "Stichwörter hinzufügen (XMP dc:subject); list_keywords zeigt vorhandene" },
            "remove_keywords": { "type": "array", "items": { "type": "string" }, "description": "Stichwörter entfernen (vor add_keywords ausgeführt, so lässt sich umbenennen)" },
            "nsfw": { "type": "boolean", "description": "Als NSFW markieren (true) bzw. Markierung aufheben (false)" },
        }, "required": ["paths"] }),
        false,
        move |a| {
            let r = set_labels(&open(&lp)?, a)?;
            ch();
            Ok(r)
        },
    ));

    let lp = p.clone();
    let ch = changed.clone();
    v.push(Tool::new(
        "set_exif",
        "EXIF-Daten ändern wie in fotoLib: Aufnahmedatum (nur das Jahr, fest setzen oder um Minuten verschieben – z. B. falsch gestellte Kamerauhr), Kamerahersteller/-modell, Objektiv, Titel, Beschreibung, Urheber, Copyright. Für einzelne Fotos (paths) oder alle Fotos eines Ordners samt Unterordnern (folder). Schreibt in die XMP-Sidecars, die Bilddateien bleiben unverändert; Sortierung, Filter und Umsortieren richten sich danach.",
        json!({ "type": "object", "properties": {
            "paths": { "type": "array", "items": { "type": "string" }, "description": "Dateien der Aufnahmen (je eine reicht)" },
            "folder": { "type": "string", "description": "Statt paths: alle Fotos dieses Ordners samt Unterordnern" },
            "year": { "type": "integer", "description": "Nur das Jahr ändern (Monat, Tag, Uhrzeit bleiben)" },
            "taken": { "type": "string", "description": "Aufnahmezeit fest setzen, JJJJ-MM-TT HH:MM[:SS] (auch für Fotos ohne Datum)" },
            "shift_minutes": { "type": "integer", "description": "Aufnahmezeit verschieben (negativ = zurück; 1 Tag = 1440)" },
            "make": { "type": "string", "description": "Kamerahersteller (leer entfernt)" },
            "model": { "type": "string", "description": "Kameramodell (leer entfernt)" },
            "lens": { "type": "string", "description": "Objektiv (leer entfernt)" },
            "title": { "type": "string" },
            "description": { "type": "string" },
            "creator": { "type": "string", "description": "Urheber, mehrere mit „;“ getrennt" },
            "copyright": { "type": "string" },
        } }),
        false,
        move |a| {
            let r = set_exif(&open(&lp)?, a)?;
            ch();
            Ok(r)
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "list_filter_fields",
        "Felder für `filters` in search_photos/create_album: Aufnahmedaten (Blende, Belichtungszeit, ISO, Brennweite, Belichtungskorrektur, Kamera, Objektiv, Blitz …) und Bildqualität, je mit Typ (range/choice/bool), vorhandenem Wertebereich bzw. häufigsten Werten. Mit `field` alle Werte eines Felds.",
        json!({ "type": "object", "properties": { "field": { "type": "string", "description": "Nur dieses Feld, mit allen vorhandenen Werten" } } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            if let Some(key) = arg_str(a, "field") {
                let f = fotocore::filter::field(key).ok_or_else(|| anyhow!("Feld „{key}“ gibt es nicht"))?;
                return field_json(&lib, f, true);
            }
            let fields: Vec<Value> = fotocore::filter::fields().into_iter().map(|f| field_json(&lib, f, false)).collect::<Result<_>>()?;
            let pending = fotocore::exif_values::pending_count(&lib.conn).unwrap_or(0);
            Ok(json!({ "fields": fields, "exif_pending_files": pending }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "list_keywords",
        "Stichwörter der Library mit Anzahl Fotos (häufigste zuerst).",
        json!({ "type": "object", "properties": { "contains": { "type": "string" }, "limit": { "type": "integer", "default": 200 } } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let c = arg_str(a, "contains").map(str::to_lowercase);
            let limit = arg_i64(a, "limit").unwrap_or(200).max(1) as usize;
            let kws: Vec<Value> = fotocore::keywords::all_for_suggestions(&lib.conn, false, fotocore::nsfw::hidden())?
                .into_iter()
                .filter(|(k, _)| c.as_ref().is_none_or(|c| k.to_lowercase().contains(c)))
                .take(limit)
                .map(|(k, n)| json!({ "keyword": k, "photos": n }))
                .collect();
            Ok(json!({ "keywords": kws }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "list_persons",
        "Personen aus der Gesichtserkennung mit Anzahl Fotos und Stichwörtern.",
        json!({ "type": "object", "properties": { "include_hidden": { "type": "boolean" } } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let hidden = arg_bool(a, "include_hidden").unwrap_or(false);
            let v = visible("x");
            let mut st = lib.conn.prepare(&format!(
                "SELECT p.id, p.name, p.keywords, p.ignored,
                        (SELECT COUNT(DISTINCT x.folder || '|' || x.stem) FROM faces x WHERE x.person_id = p.id AND x.state = 'confirmed' AND {v}),
                        (SELECT COUNT(*) FROM faces x WHERE x.suggested_id = p.id AND x.state = 'suggested' AND {v})
                 FROM persons p WHERE p.secret = 0 ORDER BY p.name COLLATE NOCASE",
            ))?;
            let rows: Vec<Value> = st
                .query_map([], |r| {
                    Ok((r.get::<_, i64>(3)? != 0, json!({
                        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "keywords": r.get::<_, String>(2)?,
                        "hidden": r.get::<_, i64>(3)? != 0, "photos": r.get::<_, i64>(4)?, "open_suggestions": r.get::<_, i64>(5)?,
                    })))
                })?
                .filter_map(|r| r.ok())
                .filter(|(ign, _)| hidden || !ign)
                .map(|(_, v)| v)
                .collect();
            Ok(json!({ "persons": rows }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "person_best_of",
        "Je Aufnahmemonat das beste Foto einer Person (Pick und Sterne zuerst, dann Bildqualität, Gesichtsgröße und frontale Haltung), ältester Monat zuerst – wie „Best of“ in fotoLib.",
        json!({ "type": "object", "properties": {
            "person": { "type": ["string", "integer"], "description": "Name oder ID der Person" },
            "from": { "type": "string", "description": "ab Monat JJJJ-MM (optional)" },
            "to": { "type": "string", "description": "bis Monat JJJJ-MM (optional)" }
        }, "required": ["person"] }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let who = a.get("person").ok_or_else(|| anyhow::anyhow!("person fehlt"))?;
            let found: Option<(i64, String)> = match (who.as_i64(), who.as_str()) {
                (Some(id), _) => lib.conn.query_row("SELECT id, name FROM persons WHERE id = ?1 AND secret = 0", [id], |r| Ok((r.get(0)?, r.get(1)?))).ok(),
                (_, Some(name)) => lib
                    .conn
                    .query_row("SELECT id, name FROM persons WHERE name = ?1 COLLATE NOCASE AND secret = 0", [name.trim()], |r| Ok((r.get(0)?, r.get(1)?)))
                    .ok(),
                _ => None,
            };
            let Some((id, name)) = found else { anyhow::bail!("Person nicht gefunden") };
            let (from, to) = (arg_str(a, "from").unwrap_or_default(), arg_str(a, "to").unwrap_or_default());
            let months: Vec<Value> = fotocore::faces::best_per_month_with(&lib, id, false)?
                .into_iter()
                .filter(|b| (from.is_empty() || b.month.as_str() >= from) && (to.is_empty() || b.month.as_str() <= to))
                .map(|b| json!({ "month": b.month, "path": b.face.path.to_string_lossy(), "taken": b.taken, "photos_in_month": b.photos }))
                .collect();
            Ok(json!({ "person": name, "months": months }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "list_folders",
        "Ordner der Library mit Anzahl Aufnahmen (Fotos und Videos, neueste zuerst).",
        json!({ "type": "object", "properties": { "contains": { "type": "string" }, "limit": { "type": "integer", "default": 100 } } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let c = arg_str(a, "contains").map(str::to_lowercase);
            let limit = arg_i64(a, "limit").unwrap_or(100).max(1) as usize;
            let mut st = lib.conn.prepare(&format!(
                "SELECT folder, COUNT(DISTINCT stem), COUNT(DISTINCT CASE WHEN kind = 'video' THEN stem END)
                 FROM files f WHERE kind IN {PHOTO_KINDS} AND {} GROUP BY folder ORDER BY folder DESC",
                visible("f")
            ))?;
            let rows: Vec<Value> = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?
                .filter_map(|r| r.ok())
                .filter(|(f, _, _)| c.as_ref().is_none_or(|c| f.to_lowercase().contains(c)))
                .take(limit)
                .map(|(f, n, v)| json!({ "folder": f, "photos": n, "videos": v }))
                .collect();
            Ok(json!({ "folders": rows }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "list_activity",
        "Letzte Änderungen an der Library (Bewertungen, Farben, Stichwörter, Gesichter, Personen, Alben, Verschieben), neueste zuerst – wie der Reiter „Aktivität“ in fotoLib. Nur lesen; Rückgängigmachen geht in fotoLib.",
        json!({ "type": "object", "properties": {
            "limit": { "type": "integer", "description": "Höchstens so viele Einträge (Standard 20, maximal 200)" },
            "kind": { "type": "string", "enum": ["rating", "color", "keywords", "faces", "person", "album_add", "album_remove", "album_create", "move", "edit"], "description": "Nur diese Art (edit = reparierte Bilder)" }
        } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let limit = arg_i64(a, "limit").unwrap_or(20).clamp(1, 200) as usize;
            let kind = match arg_str(a, "kind") {
                None => None,
                Some(k) => Some(fotocore::activity::Kind::parse(k).ok_or_else(|| anyhow::anyhow!("kind: unbekannte Art „{k}“"))?),
            };
            let out: Vec<Value> = fotocore::activity::list(&lib, limit, kind, None)?
                .into_iter()
                .map(|e| {
                    json!({
                        "id": e.id, "at": e.at, "program": e.program, "kind": e.kind.map(|k| k.as_str()), "action": e.label,
                        "photos": e.items.iter().map(|i| if i.path.is_empty() { format!("{}\\{}", i.folder, i.stem) } else { i.path.clone() }).collect::<Vec<_>>(),
                        "photo_count": e.item_count, "album": e.album.map(|(_, n)| n), "can_undo": e.can_undo && e.undone.is_none(), "undone_at": e.undone,
                    })
                })
                .collect();
            Ok(json!({ "entries": out }))
        },
    ));
    let lp = p.clone();
    v.push(Tool::new(
        "list_albums",
        "Alben: statische (feste Auswahl) und dynamische (gespeicherter Filter) mit Anzahl Fotos.",
        json!({ "type": "object", "properties": {} }),
        true,
        move |_| {
            let lib = open(&lp)?;
            let out: Vec<Value> = album::list(&lib.conn)?
                .into_iter()
                .filter(|al| !al.hidden)
                .map(|al| {
                    let count = match al.kind {
                        AlbumKind::Static => al.items,
                        AlbumKind::Dynamic => {
                            let (c, args) = al.query.sql(true);
                            lib.conn
                                .query_row(
                                    &format!("SELECT COUNT(*) FROM (SELECT 1 FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE f.kind IN {PHOTO_KINDS} AND {c} AND {} GROUP BY f.folder, f.stem)", visible("f")),
                                    rusqlite::params_from_iter(args),
                                    |r| r.get(0),
                                )
                                .unwrap_or(0)
                        }
                    };
                    json!({
                        "id": al.id, "name": al.name,
                        "kind": if al.kind == AlbumKind::Static { "static" } else { "dynamic" },
                        "filter": (al.kind == AlbumKind::Dynamic).then(|| al.query.describe()),
                        "photos": count,
                    })
                })
                .collect();
            Ok(json!({ "albums": out }))
        },
    ));

    let lp = p.clone();
    let ch = changed.clone();
    let mut aprops = photo_schema_props();
    aprops["name"] = json!({ "type": "string" });
    aprops["kind"] = json!({ "type": "string", "enum": ["static", "dynamic"], "description": "static = feste Auswahl (paths), dynamic = Filter (übrige Felder wie bei search_photos)" });
    aprops["paths"] = json!({ "type": "array", "items": { "type": "string" }, "description": "Nur statisch: Fotos, die gleich hinein sollen" });
    v.push(Tool::new(
        "create_album",
        "Album anlegen. Statisch: feste Auswahl von Fotos. Dynamisch: gespeicherter Filter, zeigt immer alle passenden Fotos. Fotos werden nie verschoben.",
        json!({ "type": "object", "properties": aprops, "required": ["name", "kind"] }),
        false,
        move |a| {
            let lib = open(&lp)?;
            let name = need_str(a, "name")?;
            if album::list(&lib.conn)?.iter().any(|x| x.name.eq_ignore_ascii_case(name)) {
                bail!("Album „{name}“ gibt es schon");
            }
            let id = match need_str(a, "kind")? {
                "dynamic" => {
                    let mut extra = Vec::new();
                    let q = query_from(a, &mut extra)?;
                    if !extra.is_empty() {
                        bail!("Ein dynamisches Album kann nur eine Bewertungsbedingung haben (min_stars oder pick oder to_delete oder unrated)");
                    }
                    album::create(&lib.conn, name, Some(&q))?
                }
                "static" => {
                    let id = album::create(&lib.conn, name, None)?;
                    let items: Vec<(String, String)> = arg_strings(a, "paths").iter().map(|p| group_of(&lib, p)).collect::<Result<_>>()?;
                    album::add_items(&lib.conn, id, &items)?;
                    id
                }
                k => bail!("kind: „{k}“ – static oder dynamic"),
            };
            ch();
            Ok(json!({ "id": id, "name": name }))
        },
    ));

    for (name, desc, add) in [
        ("add_to_album", "Fotos einem statischen Album hinzufügen (nur Zuordnung, nichts wird verschoben).", true),
        ("remove_from_album", "Fotos aus einem statischen Album nehmen (die Fotos selbst bleiben unverändert).", false),
    ] {
        let lp = p.clone();
        let ch = changed.clone();
        v.push(Tool::new(
            name,
            desc,
            json!({ "type": "object", "properties": {
                "album": { "type": ["string", "integer"], "description": "Name oder ID" },
                "paths": { "type": "array", "items": { "type": "string" } },
            }, "required": ["album", "paths"] }),
            false,
            move |a| {
                let lib = open(&lp)?;
                let al = find_album(&lib, a, "album")?;
                if al.kind != AlbumKind::Static {
                    bail!("„{}“ ist ein dynamisches Album – sein Inhalt ergibt sich aus dem Filter", al.name);
                }
                let items: Vec<(String, String)> = arg_strings(a, "paths").iter().map(|p| group_of(&lib, p)).collect::<Result<_>>()?;
                let n = if add { album::add_items(&lib.conn, al.id, &items)? } else { album::remove_items(&lib.conn, al.id, &items)? };
                ch();
                Ok(json!({ "album": al.name, if add { "added" } else { "removed" }: n }))
            },
        ));
    }

    let lp = p.clone();
    v.push(Tool::new(
        "library_stats",
        "Statistik wie in fotoLib (Ansicht → Library-Statistik): Speicherbedarf gesamt und je Dateiart und Jahr, Zeitraum, Aufnahmen je Monat, häufigste Kameras, Objektive und Stichwörter, Personen (mit Zahl ihrer Aufnahmen), Orte (Ereignisnamen der Ordner, z. B. „20130828_Hamburg“), Sterne und Pick/Reject. Größen in Bytes.",
        json!({ "type": "object", "properties": {} }),
        true,
        move |_| {
            let lib = open(&lp)?;
            // nie ausgeblendete Inhalte (MCP)
            let s = fotocore::stats::compute(&lib.conn, false)?;
            let list = |v: &[fotocore::stats::Count], bytes: bool| -> Vec<Value> {
                v.iter().map(|c| if bytes { json!({ "name": c.name, "count": c.count, "bytes": c.bytes }) } else { json!({ "name": c.name, "photos": c.count }) }).collect()
            };
            Ok(json!({
                "photos": s.groups, "files": s.files, "bytes": s.bytes, "size": fotocore::size_text(s.bytes as u64), "folders": s.folders,
                "kinds": list(&s.kinds, true),
                "first": s.first, "last": s.last, "undated": s.undated,
                "years": s.years.iter().map(|y| json!({ "year": y.name, "photos": y.count, "bytes": y.bytes })).collect::<Vec<_>>(),
                "months": s.months.iter().map(|m| json!({ "month": m.name, "photos": m.count })).collect::<Vec<_>>(),
                "cameras": list(&s.cameras, false),
                "lenses": list(&s.lenses, false),
                "top_keywords": list(&s.keywords, false),
                "persons": s.persons, "photos_with_persons": s.with_persons, "top_persons": list(&s.top_persons, false),
                "places": list(&s.places, false),
                "stars": s.stars, "picks": s.picks, "rejects": s.rejects,
            }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "find_broken_files",
        "Kaputte Bild-/Videodateien der Library finden (wie fotoLib: Ansicht → Kaputte Dateien suchen): leer, am Anfang nur Nullen oder ohne zur Endung passenden Dateikopf – lassen sich nicht öffnen. Steckt ein anderes Format drin (PNG als .jpeg), ist die Datei heil und nur falsch benannt (`broken: false`, gezählt in `wrong_extension`). Liest nur die ersten 4 KB jeder Datei, verändert nichts. Ohne `folder` wird die ganze Library geprüft (kann einige Minuten dauern). `others`: heile Formate derselben Aufnahme.",
        json!({ "type": "object", "properties": {
            "folder": { "type": "string", "description": "Nur in diesem Ordner und seinen Unterordnern prüfen" },
            "limit": { "type": "integer", "description": "Höchstens so viele Treffer zurückgeben (Standard 100)" }
        } }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let folder = arg_str(a, "folder").map(std::path::PathBuf::from);
            let limit = arg_i64(a, "limit").unwrap_or(100).clamp(1, 1000) as usize;
            // nie ausgeblendete Inhalte (MCP)
            let files = fotocore::integrity::library_files(&lib.conn, false, folder.as_deref())?;
            drop(lib);
            let found = fotocore::integrity::scan(&files, &std::sync::atomic::AtomicBool::new(false), &|_, _| {});
            Ok(json!({
                "checked": files.len(),
                "broken": found.iter().filter(|b| b.problem.is_broken()).count(),
                "wrong_extension": found.iter().filter(|b| !b.problem.is_broken()).count(),
                "files": found.iter().take(limit).map(|b| json!({
                    "path": b.path, "problem": b.text(), "broken": b.problem.is_broken(), "bytes": b.size, "others": b.others,
                })).collect::<Vec<_>>(),
            }))
        },
    ));

    let lp = p.clone();
    v.push(Tool::new(
        "library_overview",
        "Überblick: Anzahl Aufnahmen (Fotos und Videos) gesamt und je Jahr, Bewertungen, Alben, Personen, Stichwörter; dazu die aktuellen Speicherorte (Datenbank, Vorschau-Cache, Modelle, Protokolle – nur zur Information).",
        json!({ "type": "object", "properties": {} }),
        true,
        move |_| {
            let lib = open(&lp)?;
            let c = &lib.conn;
            let one = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
            let mut st = c.prepare(&format!(
                "SELECT substr(IFNULL(taken,'????'),1,4) y, COUNT(DISTINCT folder || '|' || stem),
                        COUNT(DISTINCT CASE WHEN kind = 'video' THEN folder || '|' || stem END)
                 FROM files f WHERE kind IN {PHOTO_KINDS} AND {} GROUP BY y ORDER BY y DESC",
                visible("f")
            ))?;
            let years: Vec<Value> = st
                .query_map([], |r| Ok(json!({ "year": r.get::<_, String>(0)?, "recordings": r.get::<_, i64>(1)?, "videos": r.get::<_, i64>(2)? })))?
                .filter_map(|r| r.ok())
                .collect();
            Ok(json!({
                "recordings": one(&format!("SELECT COUNT(*) FROM (SELECT 1 FROM files f WHERE kind IN {PHOTO_KINDS} AND {} GROUP BY folder, stem)", visible("f"))),
                "photos": one(&format!("SELECT COUNT(*) FROM (SELECT 1 FROM files f WHERE kind <> 'video' AND kind IN {PHOTO_KINDS} AND {} GROUP BY folder, stem)", visible("f"))),
                "videos": one(&format!("SELECT COUNT(*) FROM (SELECT 1 FROM files f WHERE kind = 'video' AND {} GROUP BY folder, stem)", visible("f"))),
                "rated": one(&format!("SELECT COUNT(*) FROM labels l WHERE rating > 0 AND {}", visible("l"))),
                "picks": one(&format!("SELECT COUNT(*) FROM labels l WHERE pick = 3 AND {}", visible("l"))),
                "rejects": one(&format!("SELECT COUNT(*) FROM labels l WHERE pick = 1 AND {}", visible("l"))),
                "to_delete": one(&format!("SELECT COUNT(*) FROM labels l WHERE to_delete = 1 AND {}", visible("l"))),
                "albums": one("SELECT COUNT(*) FROM albums WHERE secret = 0"),
                "persons": one("SELECT COUNT(*) FROM persons WHERE ignored = 0 AND secret = 0"),
                "keywords": one(&format!("SELECT COUNT(DISTINCT keyword) FROM keywords k WHERE {}", visible("k"))),
                "by_year": years,
                "storage": storage(),
            }))
        },
    ));

    let lp = p;
    v.push(Tool::new(
        "get_quality",
        "Bildqualität einer Aufnahme (beliebige Datei als Pfad), gemessen ohne KI: Gesamtwert 0–100 mit Begründung, Schärfe (am Gesicht, am Fokuspunkt, schärfster Bereich), ausgefressen/abgesoffen, Helligkeit, Rauschen, Verwacklung, ggf. KI-Wert und KI-Szene (wahrscheinlichste Szenen mit Anteil 0–1), und die Serie (gleiche Szene kurz hintereinander) mit Rang und allen Mitgliedern samt Werten. Rang in der Serie: zuerst die eigene Wahl (Pick, Sterne; abgelehnt/zu löschen hinten), dann der Serienwert (Gesamtwert ohne KI abzüglich Abzug für abgewandtes Gesicht); decided_by = gewählt (Nutzer), gemessen oder gleichauf (beste liegen nach Messung unter 3 Punkten auseinander – alle mit best=true, selbst wählen). Noch nicht gemessene Fotos misst fotoLib/fotoSync im Hintergrund.",
        json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
        true,
        move |a| {
            let lib = open(&lp)?;
            let (f, s) = group_of(&lib, need_str(a, "path")?)?;
            quality_json(&lib, &f, &s)
        },
    ));
    v
}

/// Stand der Auswertungen ([`fotocore::stats::analysis`]) für das Werkzeug `analysis_stats` in
/// fotoLib (dort sind die Modellkennungen bekannt). Szenen mit Schlüssel und deutscher
/// Bezeichnung wie im Filterfeld `scene`.
pub fn analysis_json(a: &fotocore::stats::Analysis) -> Value {
    let scenes: Vec<Value> = a
        .scenes
        .iter()
        .map(|c| {
            let label = fotocore::quality_ai::SCENES.iter().find(|s| s.0 == c.name).map(|s| s.1).unwrap_or(&c.name);
            json!({ "scene": c.name, "label": label, "photos": c.count })
        })
        .collect();
    json!({
        "photos": a.photos,
        "quality_measured": a.quality_done,
        "ai_rated": a.ai_done, "ai_outdated": a.ai_outdated,
        "scenes": scenes,
        "nude_rated": a.nude_done, "nude_likely": a.nude_likely, "nude_likely_from": fotocore::stats::NUDE_LIKELY,
        "faces": {
            "photos_to_scan": a.face_targets, "photos_scanned": a.face_scanned, "photos_with_faces": a.with_faces,
            "total": a.faces_total(), "named": a.faces_named, "suggested": a.faces_suggested, "unknown": a.faces_unknown,
            "below_limits": a.faces_small, "ignored": a.faces_ignored,
        },
        "persons": a.persons, "persons_with_faces": a.persons_with_faces,
    })
}

/// Qualität einer Aufnahme samt Serie (ausgeblendete Mitglieder fehlen in der Liste).
pub fn quality_json(lib: &Library, folder: &str, stem: &str) -> Result<Value> {
    use fotocore::quality;
    ensure_visible(lib, folder, stem)?;
    let Some(mut q) = quality::load_one(&lib.conn, folder, stem)? else {
        return Ok(json!({ "folder": folder, "name": stem, "measured": false, "note": "noch nicht gemessen – fotoLib/fotoSync misst im Hintergrund" }));
    };
    let r1 = |v: f32| (v * 10.0).round() / 10.0;
    // Rang in der Serie mit den aktuellen Bewertungen (vor der Begründung)
    let ranking = match q.series {
        Some(sr) => quality::series_ranking(&lib.conn, sr.id)?,
        None => Vec::new(),
    };
    q.standing = ranking.iter().find(|m| m.folder.eq_ignore_ascii_case(folder) && m.stem.eq_ignore_ascii_case(stem)).map(|m| m.standing);
    let mut v = json!({ "folder": folder, "name": stem, "measured": q.m.is_some(), "current": quality::is_current(&lib.conn, folder, stem)? });
    if let Some(m) = q.m {
        v["score"] = json!(r1(q.score().unwrap_or(m.score)));
        v["score_measured"] = json!(r1(m.score));
        v["reasons"] = json!(q.reasons());
        v["sharpness"] = json!({
            "value": r1(m.sharp),
            "at": match m.sharp_src { quality::SharpSource::Face => "face", quality::SharpSource::Focus => "focus", quality::SharpSource::Best => "best_area" },
            "face": m.sharp_face.map(r1),
            "focus_point": m.sharp_focus.map(r1),
            "best_area": r1(m.sharp_max),
        });
        v["clipped_highlights"] = json!(r1(m.clip_hi * 100.0) / 100.0);
        v["clipped_shadows"] = json!(r1(m.clip_lo * 100.0) / 100.0);
        v["brightness"] = json!((m.brightness * 100.0).round() / 100.0);
        v["noise"] = json!(r1(m.noise));
        v["shaken"] = json!(m.shake >= quality::SHAKE_FLAG);
        v["shake"] = json!((m.shake * 100.0).round() / 100.0);
        if let Some(k) = q.ki {
            v["ai_score"] = json!(r1(k));
        }
    } else {
        v["note"] = json!("Format nicht messbar");
    }
    // KI-Szene: wahrscheinlichste Klassen ab 5 %
    if let Some(p) = fotocore::quality_ai::scene_probs(&lib.conn, folder, stem)? {
        let mut o: Vec<(&str, f32)> = fotocore::quality_ai::SCENES.iter().map(|s| s.1).zip(p).filter(|x| x.1 >= 0.05).collect();
        o.sort_by(|a, b| b.1.total_cmp(&a.1));
        v["scene"] = json!(o.iter().map(|(l, p)| json!({ "scene": l, "share": (*p as f64 * 100.0).round() / 100.0 })).collect::<Vec<_>>());
    }
    if let (Some(sr), Some(st)) = (q.series, q.series_standing()) {
        let decided = |l: quality::Lead| match l {
            quality::Lead::Chosen => "gewählt",
            quality::Lead::Measured => "gemessen",
            quality::Lead::Tie => "gleichauf",
        };
        let mut members = Vec::new();
        for m in &ranking {
            if ensure_visible(lib, &m.folder, &m.stem).is_err() {
                continue;
            }
            let mq = quality::load_one(&lib.conn, &m.folder, &m.stem)?.unwrap_or_default();
            members.push(json!({
                "name": m.stem,
                "score": mq.score().map(r1),
                "series_value": r1(m.key),
                "rank": m.standing.rank,
                "best": m.standing.best,
                "measured_rank": mq.series.map(|x| x.rank),
            }));
        }
        v["series"] = json!({
            "rank": st.rank,
            "size": st.size,
            "best": st.best,
            "decided_by": decided(st.lead),
            "tied_best": st.ties,
            "clearly_worse": st.worse,
            "measured_rank": sr.rank,
            "best_series_value": sr.best,
            "members": members,
        });
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fotocore::meta::Meta;

    #[test]
    fn search_rate_and_albums() {
        let dir = std::env::temp_dir().join(format!("fotomcp-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let photos = dir.join("20261206_Markt");
        std::fs::create_dir_all(&photos).unwrap();
        let db = dir.join("lib.sqlite");
        {
            let lib = Library::open(&db).unwrap();
            for n in ["A.JPG", "A.RAF", "B.JPG", "C.MOV"] {
                std::fs::write(photos.join(n), b"x").unwrap();
                lib.upsert_file(&photos.join(n), &Meta::default(), n, None).unwrap();
            }
            fotocore::keywords::store(&lib.conn, &photos.to_string_lossy(), "B", &["Erika".into()], 1).unwrap();
            let ev = |ap: f64, t: f64, lens: &str| fotocore::exif_values::Values { aperture: Some(ap), shutter_s: Some(t), lens: lens.into(), flash: Some(false), ..Default::default() };
            fotocore::exif_values::store(&lib.conn, &photos.join("A.JPG").to_string_lossy(), 0, &ev(1.4, 1.0 / 250.0, "XF33")).unwrap();
            fotocore::exif_values::store(&lib.conn, &photos.join("B.JPG").to_string_lossy(), 0, &ev(8.0, 0.5, "XF56")).unwrap();
            // KI-Bewertung: A scharf, B unscharf (Rohwerte, normiert in quality_ai)
            let pf = photos.to_string_lossy();
            // A mit Szene „Tier“ (Index 5) zu 70 %
            let mut sc = vec![0.03f32; fotocore::quality_ai::SCENES.len()];
            sc[5] = 0.7;
            let c = fotocore::quality_ai::Computed { quality_raw: 0.35, sharp_raw: 0.85, scene: &sc, embedding: &[] };
            fotocore::quality_ai::store_full(&lib.conn, &pf, "A", &photos.join("A.JPG").to_string_lossy(), 0, "m", &c).unwrap();
            fotocore::quality_ai::store(&lib.conn, &pf, "B", &photos.join("B.JPG").to_string_lossy(), 0, "m", 0.05, 0.10).unwrap();
        }
        let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = changes.clone();
        let tools = tools(db.clone(), Arc::new(move || {
            c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let call = |name: &str, a: Value| (tools.iter().find(|t| t.name == name).unwrap().run)(&a);

        let all = call("search_photos", json!({})).unwrap();
        assert_eq!(all["total"], 3);
        // Filter auf Aufnahmedaten
        let f = |filters: Value| call("search_photos", json!({ "filters": filters })).map(|r| r["total"].as_i64().unwrap());
        assert_eq!(f(json!([{ "field": "aperture", "max": "f/2.8" }])).unwrap(), 1);
        assert_eq!(f(json!([{ "field": "shutter", "min": "1/250", "max": "1/250" }])).unwrap(), 1);
        assert_eq!(f(json!([{ "field": "lens", "values": ["xf56"] }])).unwrap(), 1);
        assert_eq!(f(json!([{ "field": "flash", "is": false }, { "field": "aperture", "min": 1 }])).unwrap(), 2);
        assert!(f(json!([{ "field": "gibtsnicht", "min": 1 }])).is_err());
        assert!(f(json!([{ "field": "aperture" }])).is_err());
        assert_eq!(f(json!([{ "field": "ai_sharp", "min": 0.5 }])).unwrap(), 1);
        assert_eq!(f(json!([{ "field": "ai_quality", "max": "60 %" }])).unwrap(), 2);
        let a_photo = call("get_photo", json!({ "path": photos.join("A.JPG").to_string_lossy() })).unwrap();
        assert_eq!((a_photo["ai_quality"].as_f64(), a_photo["ai_sharp"].as_f64()), (Some(0.5), Some(1.0)));
        assert_eq!((a_photo["scene"].as_str(), a_photo["scene_confidence"].as_f64()), (Some("Tier"), Some(0.7)));
        assert_eq!(f(json!([{ "field": "scene", "values": ["Tier"] }])).unwrap(), 1);
        assert_eq!(f(json!([{ "field": "scene_animal", "min": "50 %" }])).unwrap(), 1);
        assert_eq!(call("list_filter_fields", json!({ "field": "scene" })).unwrap()["values"].as_array().unwrap().len(), 1);
        let fields = call("list_filter_fields", json!({})).unwrap();
        assert!(fields["fields"].as_array().unwrap().iter().any(|x| x["field"] == "aperture" && x["range"] == "f/1,4 – f/8"));
        assert_eq!(call("list_filter_fields", json!({ "field": "lens" })).unwrap()["values"].as_array().unwrap().len(), 2);
        // Testdateien sind nur „x“ – also ohne gültigen Dateikopf
        let br = call("find_broken_files", json!({ "folder": photos.to_string_lossy(), "limit": 1 })).unwrap();
        assert_eq!(br["checked"], 4);
        assert_eq!(br["broken"], 4);
        assert_eq!(br["files"].as_array().unwrap().len(), 1);
        assert_eq!(call("find_broken_files", json!({ "folder": "Z:\\gibtsnicht" })).unwrap()["checked"], 0);
        let st = call("library_stats", json!({})).unwrap();
        assert_eq!(st["photos"], 3);
        assert!(st["bytes"].as_i64().unwrap() > 0);
        let vids = call("search_photos", json!({ "media": "videos" })).unwrap();
        assert_eq!(vids["total"], 1);
        assert_eq!(vids["photos"][0]["media"], "video");
        assert_eq!(vids["photos"][0]["path"], photos.join("C.MOV").to_string_lossy().to_string());
        assert_eq!(call("search_photos", json!({ "media": "photos" })).unwrap()["total"], 2);
        assert!(call("search_photos", json!({ "media": "x" })).is_err());
        let c_path = photos.join("C.MOV").to_string_lossy().to_string();
        assert_eq!(call("get_photo", json!({ "path": c_path })).unwrap()["media"], "video");
        let folders = call("list_folders", json!({})).unwrap();
        assert_eq!(folders["folders"][0]["photos"], 3);
        assert_eq!(folders["folders"][0]["videos"], 1);
        let a_path = photos.join("A.RAF").to_string_lossy().to_string();
        let r = call("set_rating", json!({ "paths": [a_path], "stars": 4, "pick": "pick" })).unwrap();
        assert_eq!(r["updated"], 1);
        assert!(photos.join("A.xmp").is_file());
        let good = call("search_photos", json!({ "min_stars": 3, "pick": "pick" })).unwrap();
        assert_eq!(good["total"], 1);
        assert_eq!(good["photos"][0]["path"], photos.join("A.JPG").to_string_lossy().to_string());
        assert_eq!(good["photos"][0]["files"].as_array().unwrap().len(), 2);
        assert_eq!(call("search_photos", json!({ "persons": ["erika"] })).unwrap()["total"], 1);
        // Farbmarkierung setzen, suchen, Sterne lassen sie stehen
        let r = call("set_rating", json!({ "paths": [a_path], "color": "blau" })).unwrap();
        assert_eq!(r["photos"][0]["color"], "blue");
        assert_eq!(call("search_photos", json!({ "color": "blue" })).unwrap()["total"], 1);
        assert_eq!(call("search_photos", json!({ "color": "none" })).unwrap()["total"], 2);
        assert!(call("search_photos", json!({ "color": "pink" })).is_err());
        call("set_rating", json!({ "paths": [a_path], "stars": 5 })).unwrap();
        assert_eq!(call("get_photo", json!({ "path": a_path })).unwrap()["color"], "blue");
        // Stichwörter und NSFW
        let r = call("set_rating", json!({ "paths": [a_path], "add_keywords": ["Urlaub", "Meer"], "nsfw": true })).unwrap();
        assert_eq!(r["photos"][0]["keywords"], json!(["Urlaub", "Meer", "nsfw"]));
        let r = call("set_rating", json!({ "paths": [a_path], "remove_keywords": ["meer", "nsfw"], "add_keywords": ["Strand"] })).unwrap();
        assert_eq!(r["photos"][0]["keywords"], json!(["Urlaub", "Strand"]));
        assert!(call("set_rating", json!({ "paths": [a_path], "add_keywords": ["toDelete"] })).is_err());
        call("set_rating", json!({ "paths": [a_path], "remove_keywords": ["Urlaub", "Strand"] })).unwrap();
        // EXIF-Daten: Jahr, Felder, Ordner; die Bilddatei bleibt unverändert
        let before = std::fs::read(&a_path).unwrap();
        let r = call("set_exif", json!({ "paths": [a_path], "taken": "2001-12-24 18:30", "title": "Weihnachtsmarkt", "make": "Otto", "model": "Box" })).unwrap();
        assert_eq!(r["updated"], 1);
        assert_eq!(r["photos"][0]["taken"], "2001-12-24 18:30:00");
        assert_eq!(r["photos"][0]["title"], "Weihnachtsmarkt");
        assert_eq!(r["photos"][0]["camera"], "Otto Box");
        let r = call("set_exif", json!({ "paths": [a_path], "year": 2003 })).unwrap();
        assert_eq!(r["photos"][0]["taken"], "2003-12-24 18:30:00");
        assert_eq!(r["photos"][0]["title"], "Weihnachtsmarkt", "Felder bleiben");
        let r = call("set_exif", json!({ "paths": [a_path], "shift_minutes": -90, "title": "" })).unwrap();
        assert_eq!(r["photos"][0]["taken"], "2003-12-24 17:00:00");
        assert_eq!(r["photos"][0]["title"], "");
        let r = call("set_exif", json!({ "folder": photos.to_string_lossy(), "copyright": "© Hanna" })).unwrap();
        assert!(r["updated"].as_i64().unwrap() >= 2);
        assert_eq!(std::fs::read(&a_path).unwrap(), before);
        assert!(call("set_exif", json!({ "paths": [a_path] })).is_err());
        assert!(call("set_exif", json!({ "paths": [a_path], "year": 2001, "shift_minutes": 5 })).is_err());
        assert!(call("set_exif", json!({ "paths": [a_path], "taken": "gestern" })).is_err());
        assert!(call("set_exif", json!({ "paths": [a_path], "folder": "C:\\x", "title": "x" })).is_err());

        call("create_album", json!({ "name": "Beste", "kind": "dynamic", "min_stars": 4 })).unwrap();
        call("create_album", json!({ "name": "Auswahl", "kind": "static", "paths": [photos.join("B.JPG").to_string_lossy()] })).unwrap();
        assert!(call("create_album", json!({ "name": "beste", "kind": "static" })).is_err());
        let albums = call("list_albums", json!({})).unwrap();
        assert_eq!(albums["albums"].as_array().unwrap().len(), 2);
        assert_eq!(call("search_photos", json!({ "album": "Beste" })).unwrap()["total"], 1);
        assert_eq!(call("search_photos", json!({ "album": "Auswahl" })).unwrap()["total"], 1);
        assert!(call("add_to_album", json!({ "album": "Beste", "paths": ["x"] })).is_err());
        assert_eq!(call("remove_from_album", json!({ "album": "Auswahl", "paths": [photos.join("B.JPG").to_string_lossy()] })).unwrap()["removed"], 1);
        assert!(call("set_rating", json!({ "paths": [a_path] })).is_err());
        let ov = call("library_overview", json!({})).unwrap();
        assert_eq!(ov["photos"], 2);
        assert_eq!(ov["videos"], 1);
        assert_eq!(ov["recordings"], 3);
        assert_eq!(changes.load(std::sync::atomic::Ordering::SeqCst), 13);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn quality_tool() {
        let dir = std::env::temp_dir().join(format!("fotomcp-quality-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let photos = dir.join("Serie");
        std::fs::create_dir_all(&photos).unwrap();
        let db = dir.join("lib.sqlite");
        {
            let lib = Library::open(&db).unwrap();
            let pf = photos.to_string_lossy().to_string();
            // zwei Aufnahmen 1 s auseinander, gleiche Szene (Kleinbild), verschieden scharf
            for (i, stem) in ["S1", "S2"].iter().enumerate() {
                let p = photos.join(format!("{stem}.JPG"));
                std::fs::write(&p, b"x").unwrap();
                let ps = p.to_string_lossy().to_string();
                lib.conn
                    .execute(
                        "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, ?2, ?3, 'JPG', 'jpeg', 1, 0, ?4, 'X')",
                        params![ps, pf, stem, format!("2026-05-01T10:00:0{i}")],
                    )
                    .unwrap();
                lib.conn
                    .execute(
                        "INSERT INTO quality (folder, stem, path, mtime, version, ok, sharp, sharp_src, sharp_max, clip_hi, clip_lo, brightness, noise, shake, shake_dir, score, taken, camera, tiny)
                         VALUES (?1, ?2, ?3, 0, 1, 1, ?4, 'best', ?4, 0, 0, 0.5, 0.5, 0, 0, ?4, ?5, 'X', ?6)",
                        params![pf, stem, ps, 90.0 - 50.0 * i as f64, format!("2026-05-01T10:00:0{i}"), vec![100u8; 576]],
                    )
                    .unwrap();
            }
            fotocore::quality::update_series(&lib.conn, &pf).unwrap();
        }
        let tools = tools(db.clone(), Arc::new(|| {}));
        let call = |name: &str, a: Value| (tools.iter().find(|t| t.name == name).unwrap().run)(&a);
        let q = call("get_quality", json!({ "path": photos.join("S1.png").to_string_lossy() })).unwrap();
        assert_eq!(q["measured"], true, "{q}");
        assert!(q["score"].as_f64().unwrap() > 50.0, "{q}");
        assert_eq!(q["series"]["size"], 2, "{q}");
        assert_eq!(q["series"]["members"].as_array().unwrap().len(), 2);
        assert_eq!((q["series"]["rank"].as_u64(), q["series"]["decided_by"].as_str()), (Some(1), Some("gemessen")), "{q}");
        // eigene Wahl gewinnt sofort, ohne neue Serienberechnung
        call("set_rating", json!({ "paths": [photos.join("S2.JPG").to_string_lossy()], "stars": 5, "pick": "pick" })).unwrap();
        let q = call("get_quality", json!({ "path": photos.join("S1.JPG").to_string_lossy() })).unwrap();
        assert_eq!((q["series"]["rank"].as_u64(), q["series"]["decided_by"].as_str(), q["series"]["best"].as_bool()), (Some(2), Some("gewählt"), Some(false)), "{q}");
        assert_eq!(q["series"]["measured_rank"], 1, "{q}");
        assert_eq!(q["series"]["clearly_worse"], false, "besser gemessen als das gewählte: {q}");
        assert!(call("get_quality", json!({ "path": r"C:\gibtsnicht\x.jpg" })).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
