//! `cargo run -p fotocore --example xmp_check -- <ordner>` – prüft das Zusammenführen an
//! vorhandenen Sidecars, nur im Speicher (es wird nichts geschrieben).
use fotocore::xmp::{self, Labels, Pick};
fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { walk(&p, out) } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("xmp")) { out.push(p) }
    }
}
fn strip(s: &str) -> String {
    // alles außer verwalteten Eigenschaften und Leerraum vergleichen
    let re = regex::Regex::new(r#"(?s)\s+|xmp:Rating="[^"]*"|<xmp:Rating>[^<]*</xmp:Rating>|xmp:MetadataDate="[^"]*"|<xmp:MetadataDate>[^<]*</xmp:MetadataDate>|digiKam:PickLabel="[^"]*"|<digiKam:PickLabel>[^<]*</digiKam:PickLabel>|xmlns:xmpDM="[^"]*"|xmlns:[a-zA-Z]+="[^"]*"|xmpDM:(pick|good)="[^"]*"|lc:flag="[^"]*"|<lc:flag>[^<]*</lc:flag>"#).unwrap();
    re.replace_all(s, "").to_string()
}
fn main() {
    if let Some(f) = std::env::args().nth(2) { dump(&f); return }
    let mut files = Vec::new();
    walk(std::path::Path::new(&std::env::args().nth(1).unwrap()), &mut files);
    let (mut ok, mut bad) = (0, 0);
    let mut stats = std::collections::BTreeMap::new();
    for f in &files {
        let text = match std::fs::read_to_string(f) { Ok(t) => t, Err(e) => { println!("LESEN {}: {e}", f.display()); bad += 1; continue } };
        let before = match xmp::read_labels(&text) { Ok(l) => l, Err(e) => { println!("PARSE {}: {e}", f.display()); bad += 1; continue } };
        *stats.entry(format!("{before:?}")).or_insert(0) += 1;
        let want = Labels { rating: (before.rating + 1) % 6, pick: Pick::Accepted, to_delete: !before.to_delete };
        match xmp::merge(Some(&text), &want, "2026-12-06T12:00:00+01:00").and_then(|m| {
            let back = xmp::merge(Some(&m), &before, "x")?;
            Ok((m, back))
        }) {
            Ok((_m, back)) => {
                if xmp::read_labels(&back).unwrap() != before { println!("RÜCK {}", f.display()); bad += 1; continue }
                let (a, b) = (strip(&text), strip(&back));
                if a != b && before.pick == Pick::None && !before.to_delete { println!("DIFF {}", f.display()); bad += 1; continue }
                ok += 1
            }
            Err(e) => { println!("MERGE {}: {e:#}", f.display()); bad += 1 }
        }
    }
    println!("{ok} ok, {bad} Fehler von {}", files.len());
    for (k, v) in stats { println!("{v:6} {k}") }
}
#[allow(dead_code)]
pub fn dump(f: &str) {
    let text = std::fs::read_to_string(f).unwrap();
    let before = xmp::read_labels(&text).unwrap();
    let m = xmp::merge(Some(&text), &Labels { rating: 2, pick: Pick::Accepted, to_delete: true }, "N").unwrap();
    let back = xmp::merge(Some(&m), &before, "N").unwrap();
    std::fs::write(std::env::temp_dir().join("xmp_before.xml"), &text).unwrap();
    std::fs::write(std::env::temp_dir().join("xmp_back.xml"), &back).unwrap();
}
