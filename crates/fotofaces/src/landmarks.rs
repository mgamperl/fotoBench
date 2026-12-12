//! Merkmalspunkte und Kopfdrehung für schon gefundene Gesichter nachtragen.
//!
//! Gesichter aus Scans vor dieser Funktion haben weder Merkmalspunkte noch Kopfdrehung
//! (`faces.landmarks`/`faces.yaw`). Ein Hintergrund-Thread in fotoLib (niedrige Priorität,
//! Sperrdatei `faces-landmarks.lock`, ruht während eines Backups) sucht die Gesichter dieser
//! Dateien erneut – nur Erkennung, ohne Merkmalsvektoren und Ausschnitte – und ordnet sie
//! über die Überdeckung den gespeicherten Rahmen zu (`fotocore::faces::store_landmarks`).
//! Personen, Bestätigungen, Rahmen und Merkmalsvektoren bleiben unverändert. Jede Datei
//! wird einmal bearbeitet (`face_scans.landmarks` = `LANDMARKS_VERSION`); ist alles
//! erledigt, endet der Thread. Neue Scans speichern die Punkte gleich mit.
//!
//! Die Serien-Rangfolge (`fotocore::quality::update_series`) zieht für abgewandte Gesichter
//! Punkte ab; deshalb wird jeder Ordner, in dem Werte dazugekommen sind, danach einmal neu
//! eingeordnet (die Dateien kommen nach Ordner sortiert, also ein Aufruf je Ordner).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use fotocore::faces;
use fotocore::library::Library;

use crate::engine::Engine;
use crate::{models, scan, MODEL_ID};

/// Sperre, damit nicht zwei fotoLib-Fenster gleichzeitig nachtragen.
pub fn try_lock_background() -> Option<std::fs::File> {
    fotocore::os::try_lock_file("faces-landmarks.lock")
}

/// Startet das Nachtragen auf einem eigenen Thread mit niedriger Priorität. `pause`: solange
/// `true`, wird nicht gerechnet (z. B. während eines Backups).
pub fn spawn_background(pause: impl Fn() -> bool + Send + 'static) {
    let _ = std::thread::Builder::new().name("faces-landmarks".into()).spawn(move || {
        fotocore::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(Duration::from_secs(20));
        let lib = match Library::open_default() {
            Ok(l) => l,
            Err(e) => return log::warn!("Kopfdrehung nachtragen: Library: {e:#}"),
        };
        loop {
            if pause() {
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
            let Some(_lock) = try_lock_background() else {
                std::thread::sleep(Duration::from_secs(60));
                continue;
            };
            match backfill(&lib, &pause) {
                Ok(true) => return,
                Ok(false) => std::thread::sleep(Duration::from_secs(10)),
                Err(e) => {
                    log::warn!("Kopfdrehung nachtragen: {e:#}");
                    std::thread::sleep(Duration::from_secs(600));
                }
            }
        }
    });
}

/// Arbeitet ab, bis alles erledigt ist (`true`) oder `pause` greift (`false`).
pub fn backfill(lib: &Library, pause: &dyn Fn() -> bool) -> Result<bool> {
    let (open, _) = faces::landmarks_counts(lib, MODEL_ID)?;
    if open == 0 {
        return Ok(true);
    }
    // Modelle nicht eigens herunterladen: ohne sie gibt es auch keine Gesichter nachzutragen
    if !models::present() {
        log::info!("Kopfdrehung nachtragen: Modelle fehlen, übersprungen");
        return Ok(true);
    }
    let mut engine = Engine::load(true)?;
    log::info!("Kopfdrehung nachtragen: {open} Dateien ({})", engine.device);
    let started = Instant::now();
    let (mut files, mut found) = (0usize, 0usize);
    // Ordner mit neuen Werten, der noch neu eingeordnet werden muss
    let mut dirty: Option<String> = None;
    let res = (|| -> Result<bool> {
        loop {
            if pause() {
                return Ok(false);
            }
            let todo = faces::landmarks_pending(lib, MODEL_ID, 32)?;
            if todo.is_empty() {
                log::info!("Kopfdrehung nachgetragen: {files} Dateien, {found} Gesichter in {:.0} s", started.elapsed().as_secs_f32());
                return Ok(true);
            }
            for (path, folder, _) in todo {
                if pause() {
                    return Ok(false);
                }
                if dirty.as_ref().is_some_and(|d| !d.eq_ignore_ascii_case(&folder)) {
                    update_series(lib, dirty.take());
                }
                files += 1;
                let n = one(lib, &mut engine, path)?;
                found += n;
                if n > 0 {
                    dirty = Some(folder);
                }
            }
        }
    })();
    update_series(lib, dirty);
    res
}

/// Serien eines Ordners neu einordnen (Abzug für abgewandte Gesichter); Fehler nur melden.
pub fn update_series(lib: &Library, folder: Option<String>) {
    if let Some(f) = folder
        && let Err(e) = fotocore::quality::update_series(&lib.conn, &f)
    {
        log::warn!("Serien {f}: {e:#}");
    }
}

/// Eine Datei: neu erkennen und eintragen. Nicht lesbare Dateien gelten als erledigt (die
/// normale Gesichtersuche nimmt sie sich bei einer Änderung ohnehin wieder vor).
fn one(lib: &Library, engine: &mut Engine, path: PathBuf) -> Result<usize> {
    let img = match path.is_file().then(|| scan::load_image(&path)) {
        Some(Ok(img)) => img,
        other => {
            if let Some(Err(e)) = other {
                log::debug!("Kopfdrehung {}: {e:#}", path.display());
            }
            faces::skip_landmarks(lib, &path)?;
            return Ok(0);
        }
    };
    let det = scan::detect_pose(engine, img)?;
    faces::store_landmarks(lib, &path, &det)
}
