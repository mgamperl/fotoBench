//! Auswertung der Gesichter-Vorschläge an einer Kopie der Library (nur lesend):
//! Wie oft stimmt ein Vorschlag ab welcher Ähnlichkeit, und hilft eine Serie
//! (gleicher Ordner, kurz nacheinander) mit bereits bestätigter Person?
//!
//! Positive: bestätigte Gesichter, jeweils ohne sich selbst bewertet (leave-one-out).
//! Negative: ignorierte Gesichter (Fremde) und abgelehnte Vorschläge (Gesicht ≠ Person).
//!
//! `cargo run --release -p fotocore --example face_eval -- <library.sqlite>`

use std::collections::HashMap;

use fotocore::faces::{SuggestParams, is_blurry};
use rusqlite::Connection;

struct F {
    id: i64,
    person: Option<i64>,
    state: String,
    folder: String,
    stem: String,
    bx: [f32; 4],
    emb: Vec<f32>,
    t: Option<i64>,
    blurry: bool,
}

fn emb(b: &[u8]) -> Vec<f32> {
    let mut v: Vec<f32> = b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    let i = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    let u = a[2] * a[3] + b[2] * b[3] - i;
    if u > 0.0 { i / u } else { 0.0 }
}

/// Ergebnis für ein Gesicht: vorhergesagte Person, Score, Abstand, Serien-Merkmale zur Person.
struct Pred {
    truth: Option<i64>, // Some(p) = positiv (bestätigt p); None = negativ
    rejected: Option<i64>,
    person: i64,
    score: f32,
    margin: f32,
    /// beste Kosinus-Ähnlichkeit zu einem bestätigten Gesicht derselben Person in der Serie, je Fenster
    ser: Vec<(f32, f32)>, // (cos, iou)
}

const WINDOWS: [i64; 4] = [15, 60, 300, 1800];

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur library.sqlite");
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let p = SuggestParams::default();
    // Aufnahmezeit je Aufnahme
    let mut taken: HashMap<(String, String), i64> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT lower(folder), lower(stem), MIN(taken) FROM files WHERE taken IS NOT NULL AND taken != '' GROUP BY 1, 2")?;
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (f, s, t) = r?;
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(&t, "%Y-%m-%dT%H:%M:%S") {
                taken.insert((f, s), dt.and_utc().timestamp());
            }
        }
    }
    let mut faces: Vec<F> = Vec::new();
    {
        let mut st = conn.prepare(
            "SELECT f.id, f.person_id, f.state, lower(f.folder), lower(f.stem), f.x, f.y, f.w, f.h, f.embedding, f.sharpness
             FROM faces f LEFT JOIN persons p ON p.id = f.person_id
             WHERE f.embedding IS NOT NULL AND (f.person_id IS NULL OR p.ignored = 0)",
        )?;
        for r in st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                [r.get::<_, f64>(5)? as f32, r.get::<_, f64>(6)? as f32, r.get::<_, f64>(7)? as f32, r.get::<_, f64>(8)? as f32],
                r.get::<_, Vec<u8>>(9)?,
                r.get::<_, Option<f64>>(10)?,
            ))
        })? {
            let (id, person, state, folder, stem, bx, b, sharp) = r?;
            let t = taken.get(&(folder.clone(), stem.clone())).copied();
            let blurry = is_blurry(sharp.map(|v| v as f32), bx[2]);
            faces.push(F { id, person, state, folder, stem, bx, emb: emb(&b), t, blurry });
        }
    }
    let rejections: HashMap<i64, Vec<i64>> = {
        let mut m: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut st = conn.prepare("SELECT face_id, person_id FROM face_rejections")?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
            let (f, pp) = r?;
            m.entry(f).or_default().push(pp);
        }
        m
    };
    // Beispiele je Person: Indizes bestätigter Gesichter (ausgedünnt wie in der App)
    let mut by_person: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, f) in faces.iter().enumerate() {
        if f.state == "confirmed"
            && let Some(pp) = f.person
        {
            by_person.entry(pp).or_default().push(i);
        }
    }
    for v in by_person.values_mut() {
        if v.len() > p.max_examples {
            let step = v.len() as f64 / p.max_examples as f64;
            *v = (0..p.max_examples).map(|i| v[(i as f64 * step) as usize]).collect();
        }
    }
    // Bestätigte je Ordner (für Serien, nicht ausgedünnt)
    let mut confirmed_in: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, f) in faces.iter().enumerate() {
        if f.state == "confirmed" {
            confirmed_in.entry(f.folder.as_str()).or_default().push(i);
        }
    }
    let n_conf = faces.iter().filter(|f| f.state == "confirmed").count();
    let n_ign = faces.iter().filter(|f| f.state == "ignored").count();
    eprintln!("{} Gesichter, {} bestätigt, {} ignoriert, {} mit Ablehnung, {} Personen", faces.len(), n_conf, n_ign, rejections.len(), by_person.len());

    let targets: Vec<usize> = (0..faces.len())
        .filter(|&i| {
            let f = &faces[i];
            !f.blurry && (f.state == "confirmed" || f.state == "ignored" || rejections.contains_key(&f.id))
        })
        .collect();
    let t0 = std::time::Instant::now();
    let preds: Vec<Pred> = targets
        .iter()
        .filter_map(|&i| {
            let f = &faces[i];
            let mut best = (0i64, -1.0f32);
            let mut second = -1.0f32;
            for (&pp, ex) in &by_person {
                // wie `person_score`: Mittel der k besten, ohne das Gesicht selbst
                let mut top = [-1.0f32; 8];
                let k = p.k.min(8);
                let mut n = 0;
                for &j in ex {
                    if j == i {
                        continue;
                    }
                    n += 1;
                    let s = dot(&f.emb, &faces[j].emb);
                    if s > top[k - 1] {
                        top[k - 1] = s;
                        top[..k].sort_by(|a, b| b.partial_cmp(a).unwrap());
                    }
                }
                if n == 0 {
                    continue;
                }
                let m = n.min(k);
                let s = top[..m].iter().sum::<f32>() / m as f32;
                if s > best.1 {
                    second = second.max(best.1);
                    best = (pp, s);
                } else {
                    second = second.max(s);
                }
            }
            if best.1 < 0.0 {
                return None;
            }
            // Serie: bestätigte Gesichter der vorhergesagten Person im selben Ordner, andere Aufnahme
            let ser = WINDOWS
                .iter()
                .map(|&w| {
                    let mut out = (0.0f32, 0.0f32);
                    if let (Some(t), Some(list)) = (f.t, confirmed_in.get(f.folder.as_str())) {
                        for &j in list {
                            let g = &faces[j];
                            if j == i || g.stem == f.stem || g.person != Some(best.0) {
                                continue;
                            }
                            if g.t.is_some_and(|tg| (tg - t).abs() <= w) {
                                let c = dot(&f.emb, &g.emb);
                                if c > out.0 {
                                    out = (c, iou(&f.bx, &g.bx));
                                }
                            }
                        }
                    }
                    out
                })
                .collect();
            let truth = (f.state == "confirmed").then_some(f.person).flatten();
            let rejected = rejections.get(&f.id).and_then(|v| v.contains(&best.0).then_some(best.0));
            Some(Pred { truth, rejected, person: best.0, score: best.1, margin: best.1 - second, ser })
        })
        .collect();
    eprintln!("{} bewertet in {:?}", preds.len(), t0.elapsed());

    // Richtig/falsch eines angenommenen Vorschlags
    let correct = |pr: &Pred| pr.truth == Some(pr.person);
    let wrong = |pr: &Pred| match pr.truth {
        Some(t) => t != pr.person,
        None => true, // ignoriertes Gesicht oder abgelehnte Person
    };
    let is_neg_relevant = |pr: &Pred| pr.truth.is_some() || pr.rejected.is_some() || pr.rejected.is_none();
    let total_pos = preds.iter().filter(|pr| pr.truth.is_some()).count();

    let report = |name: &str, score: &dyn Fn(&Pred) -> f32| {
        println!("\n{name}");
        println!("  Schwelle  angenommen  richtig  falsch  Präzision  Abdeckung(der bestätigten)");
        for thr in [0.40f32, 0.45, 0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80] {
            let acc: Vec<&Pred> = preds.iter().filter(|pr| is_neg_relevant(pr) && pr.margin >= p.margin && score(pr) >= thr).collect();
            let ok = acc.iter().filter(|pr| correct(pr)).count();
            let bad = acc.iter().filter(|pr| wrong(pr)).count();
            println!(
                "  {:>7.2}  {:>10}  {:>7}  {:>6}  {:>8.2}%  {:>8.1}%",
                thr,
                acc.len(),
                ok,
                bad,
                100.0 * ok as f64 / (ok + bad).max(1) as f64,
                100.0 * ok as f64 / total_pos.max(1) as f64
            );
        }
    };
    report("Heute (Mittel der 3 ähnlichsten bestätigten Gesichter)", &|pr| pr.score);
    for (wi, w) in WINDOWS.iter().enumerate() {
        report(&format!("Serie ±{w}s: max(Score, Ähnlichkeit zum Seriengesicht)"), &|pr| pr.score.max(pr.ser[wi].0));
        report(&format!("Serie ±{w}s: Score + 0,5·max(0, Serie − Score)"), &|pr| pr.score + 0.5 * (pr.ser[wi].0 - pr.score).max(0.0));
    }
    // Wie verteilt sich die Serien-Ähnlichkeit bei richtigen vs. falschen Vorhersagen?
    for (wi, w) in WINDOWS.iter().enumerate() {
        let with: Vec<&Pred> = preds.iter().filter(|pr| pr.ser[wi].0 > 0.0).collect();
        let pos = with.iter().filter(|pr| correct(pr)).count();
        let neg = with.iter().filter(|pr| wrong(pr)).count();
        println!("\nSerie ±{w}s: {} Gesichter mit bestätigtem Seriengesicht der vorhergesagten Person ({pos} richtig, {neg} falsch)", with.len());
        for c in [0.3f32, 0.4, 0.5, 0.6, 0.7] {
            let ok = with.iter().filter(|pr| pr.ser[wi].0 >= c && correct(pr)).count();
            let bad = with.iter().filter(|pr| pr.ser[wi].0 >= c && wrong(pr)).count();
            let bad_iou = with.iter().filter(|pr| pr.ser[wi].0 >= c && pr.ser[wi].1 >= 0.3 && wrong(pr)).count();
            let ok_iou = with.iter().filter(|pr| pr.ser[wi].0 >= c && pr.ser[wi].1 >= 0.3 && correct(pr)).count();
            println!("  Serie ≥ {c:.1}: {ok} richtig / {bad} falsch   ·   mit gleicher Stelle (IoU ≥ 0,3): {ok_iou} richtig / {bad_iou} falsch");
        }
    }
    Ok(())
}
