//! Kalibrierung der Freitextsuche (`fotocore::semantic::SPAN`) an einer Library-Kopie: je
//! Suchtext der beste Kosinus und die Zahl der Treffer bei verschiedenen Abständen zum Besten,
//! dazu als grobes Maß der Genauigkeit der Anteil mit KI-Szene „Tier“ (sinnvoll bei Tier-Begriffen).
//! Danach der ganze Weg wie im Suchfeld samt Zeiten. Gibt nur Zahlen aus, keine Pfade.
//!
//! Aufruf: `FOTOFACES_MODELS=<ordner> cargo run --release -p fotofaces --example text_search_eval -- <kopie.sqlite> [suchtext …]`
use std::path::Path;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let db = args.next().expect("Pfad zur Library-Kopie");
    let mut queries: Vec<String> = args.collect();
    if queries.is_empty() {
        queries = ["dog", "cat", "horse", "beach", "mountains", "snow", "sunset", "birthday cake", "christmas tree", "car", "baby", "food", "a photo of a dog", "Hund", "Strand", "Schnee", "Geburtstagstorte", "random gibberish xqzt"]
            .map(String::from)
            .to_vec();
    }
    let lib = fotocore::library::Library::open(Path::new(&db))?;
    let t = Instant::now();
    let rows: Vec<(String, String, Vec<u8>)> = {
        let mut st = lib.conn.prepare("SELECT folder, stem, vec FROM ai_embedding")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
    };
    println!("{} Bildvektoren gelesen in {:?}", rows.len(), t.elapsed());
    let animal: std::collections::HashSet<(String, String)> = {
        let mut st = lib.conn.prepare("SELECT folder, stem FROM quality_ai WHERE scene = 'animal'")?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    };
    let t = Instant::now();
    let mut enc = fotofaces::text::TextEncoder::load()?;
    println!("Textmodell geladen in {:?}", t.elapsed());
    println!("Fotos mit Szene Tier: {}", animal.len());
    let dec: Vec<Vec<f32>> = rows.iter().map(|r| fotocore::quality_ai::decode_f16(&r.2)).collect();
    let spans = [0.025f32, 0.030, 0.035, 0.040, 0.045];
    println!("Treffer = Kosinus ≥ Bester − Abstand; je Abstand: Treffer (Anteil Szene Tier)");
    println!("{:<24} {:>6} | {}", "Suchtext", "Bester", spans.map(|s| format!("{s:>13.3}")).join(""));
    for q in &queries {
        let v = enc.embed(&fotocore::semantic::prompt(q))?;
        let mut s: Vec<(f32, bool)> = dec.iter().zip(&rows).map(|(e, r)| (v.iter().zip(e).map(|(x, y)| x * y).sum::<f32>(), animal.contains(&(r.0.clone(), r.1.clone())))).collect();
        s.sort_by(|a, b| b.0.total_cmp(&a.0));
        let top = s[0].0;
        let cols = spans
            .map(|sp| {
                let n = s.iter().take_while(|x| x.0 >= top - sp).count();
                format!("{:>7} ({:>3}%)", n, s.iter().take(n).filter(|x| x.1).count() * 100 / n.max(1))
            })
            .join("");
        println!("{q:<24} {top:>6.3} | {cols}");
    }
    // Ganzer Weg wie im Suchfeld: Suchtext übersetzen (samt Grenze), Suche über `Query`
    fotofaces::text::register();
    for q in ["dog", "Hund am Strand", "sunset"] {
        let t = Instant::now();
        let ok = fotocore::semantic::prepare_blocking(q);
        let prep = t.elapsed();
        let (cond, args) = fotocore::album::Query { text: q.into(), ..Default::default() }.sql(true);
        let sql = format!("SELECT count(DISTINCT f.folder || f.stem) FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond}");
        let t = Instant::now();
        let n: i64 = lib.conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))?;
        println!("Suchfeld „{q}“: übersetzt {ok} in {prep:?}, {n} Aufnahmen in {:?}", t.elapsed());
        // zum Vergleich: dieselbe Suche ohne Bildinhalt
        fotocore::semantic::set_enabled(false);
        let (cond, args) = fotocore::album::Query { text: q.into(), ..Default::default() }.sql(true);
        fotocore::semantic::set_enabled(true);
        let sql = format!("SELECT count(DISTINCT f.folder || f.stem) FROM files f LEFT JOIN labels l ON l.folder = f.folder AND l.stem = f.stem WHERE {cond}");
        let t = Instant::now();
        let n: i64 = lib.conn.query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))?;
        println!("   ohne Bildinhalt: {n} Aufnahmen in {:?}", t.elapsed());
    }
    Ok(())
}
