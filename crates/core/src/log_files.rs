//! Protokolle kürzen: Zeilen, die älter als die eingestellte Zahl Tage sind
//! (`sync_config::Config::log_keep_days`), fliegen aus allen `*.log` im Protokollordner
//! (`paths::log_dir`). fotoSync ruft [`prune`] beim Start und einmal am Tag auf.
//!
//! Die Programme schreiben jede Zeile mit Datum (RFC 3339, `2026-12-12T14:03:59…`). Zeilen ohne Datum (Fortsetzungen,
//! ältere Protokolle) gehören zur Zeile davor; stehen sie ganz oben, bleiben sie, bis die Datei
//! als Ganzes zu alt ist. Gekürzt wird an Ort und Stelle (kein Umbenennen), weil die laufenden
//! Programme ihre Datei offen halten und weiter anhängen.

use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

/// Alle `*.log` in `dir` auf die letzten `days` Tage kürzen (0 = nichts tun). Ganz alte Dateien
/// (seit `days` Tagen unverändert) werden gelöscht. Gibt die Zahl entfernter Zeilen zurück.
pub fn prune(dir: &Path, days: u32) -> Result<usize> {
    if days == 0 {
        return Ok(0);
    }
    let cutoff_time = SystemTime::now() - Duration::from_secs(days as u64 * 86_400);
    let cutoff = (chrono::Local::now() - chrono::Duration::days(days as i64)).format("%Y-%m-%d").to_string();
    let mut removed = 0;
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(0) };
    for e in entries.flatten() {
        let path = e.path();
        if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("log")) || !path.is_file() {
            continue;
        }
        let modified = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::now());
        if modified < cutoff_time {
            let lines = std::fs::read_to_string(&path).map(|t| t.lines().count()).unwrap_or(0);
            if std::fs::remove_file(&path).is_ok() {
                removed += lines;
            }
            continue;
        }
        removed += prune_file(&path, &cutoff).with_context(|| format!("{} kürzen", path.display()))?;
    }
    Ok(removed)
}

/// Zeilen vor dem Datum `cutoff` (`JJJJ-MM-TT`) aus einer Datei entfernen.
fn prune_file(path: &Path, cutoff: &str) -> Result<usize> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let (kept, removed) = keep_lines(&text, cutoff);
    if removed > 0 {
        std::fs::write(path, kept)?;
    }
    Ok(removed)
}

/// Text ohne die Zeilen vor `cutoff`; Zeilen ohne Datum gehören zur vorigen.
fn keep_lines(text: &str, cutoff: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    let mut keep = true;
    for line in text.split_inclusive('\n') {
        if let Some(date) = line_date(line) {
            keep = date >= cutoff;
        }
        if keep {
            out.push_str(line);
        } else {
            removed += 1;
        }
    }
    (out, removed)
}

/// Datum am Zeilenanfang (`JJJJ-MM-TT`), falls vorhanden.
fn line_date(line: &str) -> Option<&str> {
    let d = line.get(..10)?;
    let b = d.as_bytes();
    let ok = b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    ok.then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_recent_and_continuations() {
        let text = "alte Zeile ohne Datum\n2026-01-01 10:00:00 [INFO] alt\nFortsetzung alt\n2026-03-01 10:00:00 [INFO] neu\nFortsetzung neu\n";
        let (kept, removed) = keep_lines(text, "2026-02-01");
        assert_eq!(kept, "alte Zeile ohne Datum\n2026-03-01 10:00:00 [INFO] neu\nFortsetzung neu\n");
        assert_eq!(removed, 2);
    }

    #[test]
    fn prune_dir() {
        let dir = std::env::temp_dir().join(format!("fotocore-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        std::fs::write(dir.join("a.log"), format!("2000-01-01 00:00:00 alt\n{today} 10:00:00 heute\n")).unwrap();
        std::fs::write(dir.join("b.txt"), "2000-01-01 00:00:00 bleibt\n").unwrap();
        assert_eq!(prune(&dir, 0).unwrap(), 0);
        assert_eq!(prune(&dir, 30).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(dir.join("a.log")).unwrap(), format!("{today} 10:00:00 heute\n"));
        assert!(dir.join("b.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
