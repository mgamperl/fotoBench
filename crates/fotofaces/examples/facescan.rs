//! Probelauf ohne Oberfläche: `facescan <library.sqlite> <ordner> [<übersicht.jpg>]`
//!
//! Trägt die Fotos des Ordners in die angegebene (Test-)Library ein, sucht Gesichter und
//! gibt die Gruppen unbekannter Gesichter aus; optional als Kontaktabzug.
//! Nur mit Kopien verwenden (`LOCALAPPDATA`/`FOTOFACES_MODELS` ggf. umlenken).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use fotocore::faces::{self, Scope};
use fotocore::library::{Kind, Library};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let lib_path = PathBuf::from(args.next().expect("library.sqlite"));
    let folder = PathBuf::from(args.next().expect("ordner"));
    let sheet = args.next().map(PathBuf::from);
    let lib = Library::open(&lib_path)?;
    let mut n = 0;
    for e in walk(&folder) {
        let ext = e.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        if matches!(Kind::from_ext(&ext), Kind::Jpeg | Kind::Raw) {
            lib.upsert_file(&e, &fotocore::meta::read(&e, false), "", None)?;
            n += 1;
        }
    }
    println!("{n} Dateien eingetragen");
    let t = Instant::now();
    let job = fotofaces::scan::ScanJob::start(Scope::Folder { path: folder.clone(), recursive: true }, lib_path.clone(), || {});
    let mut last = String::new();
    loop {
        let p = job.snapshot();
        let line = format!("{} {}/{} Gesichter {} Fehler {} {:.1}/s {} Rechenzeit {:.1} s", p.stage, p.done, p.total, p.faces, p.errors, p.rate, p.device, p.infer_secs);
        if line != last {
            println!("{line}");
            last = line;
        }
        if p.finished {
            if let Some(e) = p.error {
                anyhow::bail!(e);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("Dauer {:.1} s", t.elapsed().as_secs_f32());
    let yaws = |lib: &Library| -> anyhow::Result<Vec<(i64, String, Option<f64>)>> {
        let mut st = lib.conn.prepare("SELECT id, stem, yaw FROM faces ORDER BY id")?;
        let v = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        Ok(v)
    };
    println!("Kopfdrehung nach dem Scan: {:?}", yaws(&lib)?);
    // Probe: `FACESCAN_BACKFILL=1` löscht Merkmalspunkte/Kopfdrehung (Stand vor der Funktion)
    // und trägt sie wie der Hintergrund-Thread von fotoLib nach
    if std::env::var_os("FACESCAN_BACKFILL").is_some() {
        lib.conn.execute_batch("UPDATE faces SET landmarks = NULL, yaw = NULL; UPDATE face_scans SET landmarks = 0;")?;
        let t = Instant::now();
        fotofaces::landmarks::backfill(&lib, &|| false)?;
        println!("Nachgetragen in {:.1} s: {:?}", t.elapsed().as_secs_f32(), yaws(&lib)?);
    }
    let clusters = faces::unknown_clusters(&lib)?;
    println!("{} Gruppen: {:?}", clusters.len(), clusters.iter().map(|c| c.faces.len()).collect::<Vec<_>>());
    // Probe: `FACESCAN_NAME=Name:Anzahl` benennt so viele Gesichter der größten Gruppe,
    // schreibt die Sidecars und berechnet Vorschläge
    if let Ok(spec) = std::env::var("FACESCAN_NAME")
        && let Some((name, n)) = spec.split_once(':')
        && let Some(c) = clusters.first()
    {
        let ids: Vec<i64> = c.faces.iter().take(n.parse().unwrap_or(3)).map(|f| f.id).collect();
        let (_, groups) = faces::name_faces(&lib, &ids, name)?;
        for (folder, stem) in &groups {
            fotocore::xmp_faces::write_group(&lib, folder, stem, &[])?;
        }
        let s = faces::refresh_suggestions(&lib, &faces::SuggestParams::default())?;
        println!("{} Gesichter als {name} benannt, {} Sidecars geschrieben, {s} Vorschläge", ids.len(), groups.len());
    }
    if let Some(sheet) = sheet {
        let cell = 80u32;
        let rows: Vec<_> = clusters.iter().filter(|c| c.faces.len() > 1).take(14).collect();
        let cols = 14u32;
        let mut img = image::RgbImage::from_pixel(cols * cell, rows.len().max(1) as u32 * cell, image::Rgb([30, 30, 30]));
        for (r, c) in rows.iter().enumerate() {
            for (i, f) in c.faces.iter().take(cols as usize).enumerate() {
                if let Ok(cimg) = fotofaces::scan::crop_image(&f.path, &f.bx) {
                    let s = cimg.resize_exact(cell - 4, cell - 4, image::imageops::FilterType::Triangle).to_rgb8();
                    image::imageops::overlay(&mut img, &s, (i as u32 * cell + 2) as i64, (r as u32 * cell + 2) as i64);
                }
            }
        }
        img.save(&sheet)?;
        println!("Übersicht {}", sheet.display());
    }
    Ok(())
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                v.extend(walk(&p));
            } else {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}
