//! NSFW-Markierung: Ein Foto ist „nicht jugendfrei“, wenn es das Stichwort [`KEYWORD`] trägt
//! (XMP `dc:subject`, in der Library die Tabelle `keywords`). Mit „NSFW ausblenden“
//! (fotoLib, Menü Anzeige; `hide_nsfw` in `fotorating.toml`) verschwinden solche Aufnahmen
//! überall, wo gefiltert wird ([`crate::album::Query::sql`]).
//!
//! Hat nichts mit den ausgeblendeten Ordnern/Alben ([`crate::hidden`]) zu tun: Das hier ist
//! eine sichtbare Markierung, die jeder setzen und wieder entfernen kann.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::Result;
use rusqlite::Connection;

/// Stichwort der Markierung.
pub const KEYWORD: &str = "nsfw";

/// 0 = noch nicht gelesen, 1 = einblenden, 2 = ausblenden
static HIDE: AtomicU8 = AtomicU8::new(0);

/// „NSFW ausblenden“ eingeschaltet? Ohne [`set_hidden`] aus `fotorating.toml` gelesen
/// (so halten sich auch fotoViewer und der MCP-Server von fotoSync daran).
pub fn hidden() -> bool {
    match HIDE.load(Ordering::Relaxed) {
        0 => {
            let on = std::fs::read_to_string(crate::paths::app_dir().join("fotorating.toml"))
                .map(|s| s.lines().any(|l| l.split('#').next().unwrap_or("").replace(' ', "") == "hide_nsfw=true"))
                .unwrap_or(false);
            let _ = HIDE.compare_exchange(0, if on { 2 } else { 1 }, Ordering::Relaxed, Ordering::Relaxed);
            HIDE.load(Ordering::Relaxed) == 2
        }
        v => v == 2,
    }
}

/// Schalter für diesen Prozess setzen (fotoLib speichert ihn selbst in den Einstellungen).
pub fn set_hidden(on: bool) {
    HIDE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

/// Trägt eine Stichwortliste die Markierung?
pub fn is_nsfw(keywords: &[String]) -> bool {
    keywords.iter().any(|k| k.trim().eq_ignore_ascii_case(KEYWORD))
}

/// SQL-Bedingung: Aufnahme der Zeile `alias` (Spalten `folder`, `stem`) ist nicht markiert.
pub fn not_nsfw_sql(alias: &str) -> String {
    format!("NOT EXISTS (SELECT 1 FROM keywords nk WHERE nk.folder = {alias}.folder AND nk.stem = {alias}.stem AND nk.keyword = '{KEYWORD}')")
}

/// Wie [`not_nsfw_sql`], aber nur bei eingeschaltetem „NSFW ausblenden“ (sonst `1`).
pub fn visible_sql(alias: &str) -> String {
    if hidden() { not_nsfw_sql(alias) } else { "1".into() }
}

/// Pfade (klein geschrieben) aller Dateien markierter Aufnahmen – um Vorschaubilder außerhalb
/// der gefilterten Ansichten (z. B. Duplikate) zurückzuhalten.
pub fn paths(conn: &Connection) -> Result<HashSet<String>> {
    let mut st = conn.prepare(&format!(
        "SELECT f.path FROM files f WHERE EXISTS (SELECT 1 FROM keywords nk WHERE nk.folder = f.folder AND nk.stem = f.stem AND nk.keyword = '{KEYWORD}')"
    ))?;
    let rows = st.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(|r| r.ok()).map(|p| p.to_lowercase()).collect())
}
