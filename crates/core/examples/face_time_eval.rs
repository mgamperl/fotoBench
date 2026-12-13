//! Auswertung: Hilft die Aufnahmezeit bei den Gesichter-Vorschlägen? (Kopie der Library,
//! nur lesend.) Kinder verändern sich schnell: ein Baby-Foto passt oft besser zu den
//! Baby-Fotos eines Geschwisters als zu den aktuellen Fotos des Kindes selbst.
//!
//! Verglichen wird das heutige Maß (Mittel der `k` ähnlichsten bestätigten Gesichter, egal
//! aus welcher Zeit) mit zeitabhängigen Varianten: Beispiele, die zeitlich weiter weg liegen
//! als das zeitlich nächste Beispiel derselben Person, verlieren je Jahr Abstand `λ` an
//! Ähnlichkeit (gedeckelt). Hat eine Person aus der Zeit des Fotos keine Beispiele, ändert
//! sich für sie nichts.
//!
//! Positive: bestätigte Gesichter (leave-one-out, ohne Gesichter vom selben Tag, damit
//! nicht die Serie das Ergebnis macht). Negative: ignorierte Gesichter und abgelehnte
//! Vorschläge.
//!
//! Ergebnis an einer echten Library (Dezember 2026): keine Zeit-Variante war besser als das Maß
//! ohne Zeit (weniger Gesichter mit der richtigen Person auf Platz 1), daher nicht eingebaut.
//!
//! Zweiter Teil: Fotos mit mehreren Gesichtern. Früher bekam ein Gesicht, das seine Person an
//! ein ähnlicheres Gesicht desselben Fotos verlor, seine nächstbeste Person (Ersatz); heute
//! ([`assign_photo`]) bekommt es keinen Vorschlag. Gemessen lag der Ersatz nur in etwa einem von
//! fünf Fällen richtig.
//!
//! `cargo run --release -p fotocore --example face_time_eval -- <library.sqlite>`

use std::collections::{HashMap, HashSet};

use fotocore::faces::{Ranked, SuggestParams, assign_photo, is_blurry, pick_person};
use rusqlite::Connection;

struct F {
    id: i64,
    person: Option<i64>,
    state: String,
    photo: String,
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

const DAY: i64 = 86_400;
const YEAR_SECS: f32 = 365.25 * 86_400.0;

/// Mittel der `k` ähnlichsten Beispiele; Beispiele, die zeitlich weiter weg liegen als das
/// nächste, verlieren je Jahr Mehrabstand `lambda` (höchstens `cap`).
fn time_score(emb: &[f32], examples: &[&[f32]], times: &[Option<i64>], t: Option<i64>, k: usize, lambda: f32, cap: f32) -> f32 {
    let gap = |i: usize| -> Option<f32> { Some((times.get(i).copied().flatten()? - t?).abs() as f32 / YEAR_SECS) };
    let nearest = if lambda > 0.0 { (0..examples.len()).filter_map(gap).fold(f32::INFINITY, f32::min) } else { f32::INFINITY };
    let mut s: Vec<f32> = examples
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let d: f32 = emb.iter().zip(e.iter()).map(|(a, b)| a * b).sum();
            match gap(i) {
                Some(g) if nearest.is_finite() => d - (lambda * (g - nearest)).min(cap),
                _ => d,
            }
        })
        .collect();
    s.sort_by(|a, b| b.total_cmp(a));
    let n = s.len().min(k.max(1));
    if n == 0 { -1.0 } else { s[..n].iter().sum::<f32>() / n as f32 }
}

/// Frühere Regel: wer die Person an ein ähnlicheres Gesicht verliert, bekommt die nächstbeste.
fn assign_with_fallback(faces: &[Vec<Ranked>], p: &SuggestParams) -> Vec<Option<(i64, f32)>> {
    let mut used: HashSet<i64> = HashSet::new();
    let mut out = vec![None; faces.len()];
    let mut open: Vec<usize> = (0..faces.len()).collect();
    loop {
        let best = open
            .iter()
            .enumerate()
            .filter_map(|(k, &i)| pick_person(&faces[i], |pid| used.contains(&pid), p).map(|b| (k, i, b)))
            .max_by(|a, b| a.2.1.total_cmp(&b.2.1));
        let Some((k, i, (pid, s))) = best else { break };
        out[i] = Some((pid, s));
        used.insert(pid);
        open.swap_remove(k);
    }
    out
}

/// Ergebnis je Gesicht und Variante: (Person, Score, Abstand zur zweitbesten)
type Pred = (i64, f32, f32);

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur library.sqlite");
    let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let p = SuggestParams::default();
    let mut taken: HashMap<(String, String), i64> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT lower(folder), lower(stem), MIN(taken) FROM files WHERE taken IS NOT NULL AND taken != '' GROUP BY 1, 2")?;
        for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (f, s, t) = r?;
            if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(t.get(..19).unwrap_or(&t), "%Y-%m-%dT%H:%M:%S") {
                taken.insert((f, s), dt.and_utc().timestamp());
            }
        }
    }
    let mut faces: Vec<F> = Vec::new();
    {
        let mut st = conn.prepare(
            "SELECT f.id, f.person_id, f.state, lower(f.folder), lower(f.stem), f.w, f.embedding, f.sharpness, lower(f.path)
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
                r.get::<_, f64>(5)? as f32,
                r.get::<_, Vec<u8>>(6)?,
                r.get::<_, Option<f64>>(7)?,
                r.get::<_, String>(8)?,
            ))
        })? {
            let (id, person, state, folder, stem, w, b, sharp, photo) = r?;
            let t = taken.get(&(folder, stem)).copied();
            faces.push(F { id, person, state, photo, emb: emb(&b), t, blurry: is_blurry(sharp.map(|v| v as f32), w) });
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
    let targets: Vec<usize> = (0..faces.len())
        .filter(|&i| {
            let f = &faces[i];
            !f.blurry && f.t.is_some() && (f.state == "confirmed" || f.state == "ignored" || rejections.contains_key(&f.id))
        })
        .collect();
    let total_pos = targets.iter().filter(|&&i| faces[i].state == "confirmed").count();
    eprintln!("{} Gesichter, {} bewertet ({} bestätigt), {} Personen", faces.len(), targets.len(), total_pos, by_person.len());

    // Varianten: (Name, λ je Jahr, Deckel)
    // λ < 0: nur Beispiele aus ±|λ| Jahren, wenn es davon mindestens `cap` gibt, sonst alle
    let variants: [(&str, f32, f32); 6] = [
        ("heute (ohne Zeit)", 0.0, 0.0),
        ("λ 0,02/Jahr, max 0,08", 0.02, 0.08),
        ("Fenster ±1 Jahr (ab 3 Beispielen)", -1.0, 3.0),
        ("Fenster ±2 Jahre (ab 3 Beispielen)", -2.0, 3.0),
        ("Fenster ±3 Jahre (ab 3 Beispielen)", -3.0, 3.0),
        ("Fenster ±2 Jahre (ab 10 Beispielen)", -2.0, 10.0),
    ];
    let mut preds: Vec<Vec<Option<Pred>>> = vec![Vec::new(); variants.len()];
    // die besten 8 Personen je Gesicht und Variante (für den Foto-Vergleich)
    let mut tops: Vec<Vec<Vec<(i64, f32)>>> = vec![Vec::new(); variants.len()];
    let mut embs: Vec<&[f32]> = Vec::new();
    let mut times: Vec<Option<i64>> = Vec::new();
    for &i in &targets {
        let f = &faces[i];
        let t = f.t.expect("gefiltert");
        let mut per: Vec<Vec<(i64, f32)>> = vec![Vec::new(); variants.len()];
        for (&pp, ex) in &by_person {
            embs.clear();
            times.clear();
            for &j in ex {
                // ohne sich selbst und ohne denselben Tag (sonst entscheidet die Serie)
                if j == i || faces[j].t.is_some_and(|tj| (tj - t).abs() < DAY) {
                    continue;
                }
                embs.push(&faces[j].emb);
                times.push(faces[j].t);
            }
            if embs.is_empty() {
                continue;
            }
            for (vi, &(_, lambda, cap)) in variants.iter().enumerate() {
                let s = if lambda < 0.0 {
                    let w = (-lambda * 365.25 * 86_400.0) as i64;
                    let near: Vec<&[f32]> = embs.iter().zip(&times).filter(|(_, tj)| tj.is_some_and(|tj| (tj - t).abs() <= w)).map(|(e, _)| *e).collect();
                    if near.len() >= cap as usize { time_score(&f.emb, &near, &[], None, p.k, 0.0, 0.0) } else { time_score(&f.emb, &embs, &[], None, p.k, 0.0, 0.0) }
                } else {
                    time_score(&f.emb, &embs, &times, Some(t), p.k, lambda, cap)
                };
                per[vi].push((pp, s));
            }
        }
        for (vi, mut v) in per.into_iter().enumerate() {
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            preds[vi].push(v.first().map(|&(pp, s)| (pp, s, s - v.get(1).map_or(-1.0, |x| x.1))));
            v.truncate(8);
            tops[vi].push(v);
        }
    }

    for (vi, (name, _, _)) in variants.iter().enumerate() {
        println!("\n{name}");
        // Rang 1 ohne Schwelle: wie oft ist die ähnlichste Person die richtige?
        let mut top_ok = 0;
        for (n, &i) in targets.iter().enumerate() {
            if faces[i].state == "confirmed" && preds[vi][n].is_some_and(|pr| Some(pr.0) == faces[i].person) {
                top_ok += 1;
            }
        }
        println!("  Rang 1 richtig: {top_ok} von {total_pos} ({:.2} %)", 100.0 * top_ok as f64 / total_pos.max(1) as f64);
        println!("  Schwelle  angenommen  richtig  falsch  Präzision  Abdeckung");
        for thr in [0.40f32, 0.45, 0.50, 0.55, 0.60, 0.65, 0.70] {
            let (mut ok, mut bad) = (0usize, 0usize);
            for (n, &i) in targets.iter().enumerate() {
                let Some((pp, s, m)) = preds[vi][n] else { continue };
                if s < thr || m < p.margin {
                    continue;
                }
                let f = &faces[i];
                if f.state == "confirmed" && f.person == Some(pp) {
                    ok += 1;
                } else if f.state == "confirmed" || f.state == "ignored" || rejections.get(&f.id).is_some_and(|r| r.contains(&pp)) {
                    bad += 1;
                }
            }
            println!(
                "  {thr:>7.2}  {:>10}  {ok:>7}  {bad:>6}  {:>8.2}%  {:>7.1}%",
                ok + bad,
                100.0 * ok as f64 / (ok + bad).max(1) as f64,
                100.0 * ok as f64 / total_pos.max(1) as f64
            );
        }
    }

    // Fotos mit mehreren bewerteten Gesichtern
    let mut by_photo: HashMap<&str, Vec<usize>> = HashMap::new();
    for (n, &i) in targets.iter().enumerate() {
        by_photo.entry(faces[i].photo.as_str()).or_default().push(n);
    }
    by_photo.retain(|_, v| v.len() >= 2);
    let judge = |n: usize, pp: i64| -> Option<bool> {
        let f = &faces[targets[n]];
        if f.state == "confirmed" {
            Some(f.person == Some(pp))
        } else if f.state == "ignored" || rejections.get(&f.id).is_some_and(|r| r.contains(&pp)) {
            Some(false)
        } else {
            None
        }
    };
    println!("
Fotos mit mehreren Gesichtern: {} Fotos, {} Gesichter", by_photo.len(), by_photo.values().map(Vec::len).sum::<usize>());
    for (vi, (name, _, _)) in variants.iter().enumerate() {
        if vi != 0 && vi != 3 {
            continue;
        }
        println!("
{name}");
        println!("  Regel                                  Vorschläge  richtig  falsch  Präzision   davon Ersatzperson (richtig/falsch)");
        let none = HashSet::new();
        let (mut a_ok, mut a_bad, mut b_ok, mut b_bad, mut fb_ok, mut fb_bad) = (0, 0, 0, 0, 0, 0);
        for idx in by_photo.values() {
            let ranked: Vec<Vec<Ranked>> = idx.iter().map(|&n| tops[vi][n].iter().map(|&(pp, s)| (pp, s, s)).collect()).collect();
            let a = assign_with_fallback(&ranked, &p);
            let b = assign_photo(&ranked, &none, &p);
            for (k, &n) in idx.iter().enumerate() {
                if let Some((pp, _)) = a[k]
                    && let Some(ok) = judge(n, pp)
                {
                    if ok { a_ok += 1 } else { a_bad += 1 }
                    // Ersatzperson: nicht die beste Person des Gesichts
                    if ranked[k].first().is_some_and(|r| r.0 != pp) {
                        if ok { fb_ok += 1 } else { fb_bad += 1 }
                    }
                }
                if let Some((pp, _)) = b[k]
                    && let Some(ok) = judge(n, pp)
                {
                    if ok { b_ok += 1 } else { b_bad += 1 }
                }
            }
        }
        let pr = |ok: usize, bad: usize| 100.0 * ok as f64 / (ok + bad).max(1) as f64;
        println!("  früher: nächstbeste Person als Ersatz  {:>10}  {a_ok:>7}  {a_bad:>6}  {:>8.2}%   {fb_ok}/{fb_bad}", a_ok + a_bad, pr(a_ok, a_bad));
        println!("  heute: nur beste Person, sonst nichts  {:>10}  {b_ok:>7}  {b_bad:>6}  {:>8.2}%", b_ok + b_bad, pr(b_ok, b_bad));
    }
    Ok(())
}
