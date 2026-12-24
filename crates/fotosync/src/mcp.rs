//! MCP-Server des Hintergrunddienstes (`http://127.0.0.1:47811/mcp`): Sync- und Backup-Status,
//! Verläufe, Backup starten/abbrechen, Karte synchronisieren, Pause – plus die gemeinsamen
//! Library-Werkzeuge (Suche, Bewertungen, Alben), da der Dienst immer läuft.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use fotomcp::{arg_bool, arg_i64, Server, Tool};
use serde_json::{json, Value};

use crate::backup;
use crate::config::Config;
use crate::system::format_bytes;

/// Aktueller Status des Dienstes (Text im Tray-Menü).
pub static STATUS: Mutex<String> = Mutex::new(String::new());

fn ts(t: i64) -> String {
    if t <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

fn status() -> Result<Value> {
    let cfg = Config::load()?;
    let idx = backup::Index::open_default().ok();
    let drives = backup::list_drives();
    let pairs: Vec<Value> = cfg
        .backups
        .iter()
        .map(|p| {
            let info = idx.as_ref().map(|i| i.run_info(&p.id)).unwrap_or_default();
            let connected = drives.iter().find(|d| !p.drive_id.is_empty() && backup::read_drive_marker(&d.root).as_deref() == Some(p.drive_id.as_str()));
            json!({
                "id": p.id,
                "name": p.name,
                "source": p.source,
                "extra_folders": p.folders,
                "drive": p.drive_label,
                "drive_connected": connected.map(|d| d.root.clone()),
                "target_folder": p.target_folder,
                "enabled": p.enabled,
                "interval_hours": p.interval_hours,
                "last_run_start": ts(info.last_start),
                "last_run_end": ts(info.last_end),
                "last_ok": info.ok,
                "last_summary": info.summary,
                "last_files": info.files,
                "last_bytes": format_bytes(info.bytes),
                "incomplete": info.incomplete(),
                "pending": info.pending_text(),
                // Sicherung der Library-Datenbank nach `<Ziel>\_fotoSync` (ohne ausgeblendete Inhalte)
                "library_db": json!({
                    "enabled": p.library_db,
                    "keep": p.library_db_keep,
                    "last_backup": (info.db_backup_at > 0).then(|| ts(info.db_backup_at)),
                    "last_file": (!info.db_backup.is_empty()).then(|| info.db_backup.clone()),
                    "last_error": (!info.db_backup_error.is_empty()).then(|| info.db_backup_error.clone()),
                }),
            })
        })
        .collect();
    let live = backup::read_live().unwrap_or_default();
    let u = fotocore::update::Status::load();
    let update = json!({
        "available": u.newer_available().map(|v| v.to_string()),
        "last_check": ts(u.checked_at),
        "activity": u.activity,
        "error": u.error,
        "auto_install": cfg.update_auto,
    });
    Ok(json!({
        "status": STATUS.lock().map(|s| s.clone()).unwrap_or_default(),
        "auto_sync_paused": PAUSED.get().is_some_and(|p| p.load(Ordering::SeqCst)),
        "last_sync": cfg.last_sync,
        "photo_folder": cfg.photo_folder,
        "video_folder": cfg.video_folder,
        "backup_running": live.running,
        "backup_live": live.running.then(|| json!({
            "name": live.name, "drive": live.drive, "started": ts(live.started), "text": live.text,
            "waiting_for_sd_sync": live.paused,
        })),
        "backups": pairs,
        "known_cards": cfg.cards.iter().map(|c| json!({ "name": c.name, "mode": format!("{:?}", c.mode), "auto_eject": c.auto_eject })).collect::<Vec<_>>(),
        "version": fotocore::update::VERSION,
        "update": update,
    }))
}

fn sync_history(a: &Value) -> Result<Value> {
    let h = crate::history::History::open_default()?;
    let limit = arg_i64(a, "limit").unwrap_or(20).clamp(1, 200) as usize;
    let runs: Vec<Value> = h
        .runs(limit)
        .into_iter()
        .map(|r| {
            json!({
                "id": r.id, "started": ts(r.started), "ended": ts(r.ended), "card": r.card_name, "drive": r.drive, "event": r.event,
                "files": r.files, "copied": r.copied, "copied_bytes": format_bytes(r.copied_bytes), "already_present": r.present,
                "failed": r.failed, "deleted_from_card": r.deleted, "cancelled": r.cancelled, "ok": r.ok,
                "folders": r.folders.lines().collect::<Vec<_>>(),
                "errors": r.errors.lines().collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "runs": runs }))
}

fn backup_history(a: &Value) -> Result<Value> {
    let idx = backup::Index::open_default()?;
    let limit = arg_i64(a, "limit").unwrap_or(20).clamp(1, 200) as usize;
    let cfg = Config::load()?;
    let name = |id: &str| cfg.backups.iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| id.to_string());
    let runs: Vec<Value> = idx
        .history(None, limit)
        .into_iter()
        .map(|e| {
            json!({
                "backup": name(&e.pair), "started": ts(e.started), "ended": ts(e.ended), "ok": e.ok, "cancelled": e.cancelled,
                "summary": e.summary, "copied": e.copied, "copied_bytes": format_bytes(e.copied_bytes), "removed": e.removed,
                "purged": e.purged, "verified": e.verified, "repaired": e.repaired,
                "not_finished": (!e.interrupted.is_empty()).then(|| e.interrupted.clone()),
                "pending": backup::pending_text(e.pending_files, e.pending_bytes),
                "errors": e.errors.lines().take(50).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "runs": runs }))
}

static PAUSED: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

/// Startet den Server. `sync_now` stößt den Sync eingesteckter Karten an (gibt die Laufwerke zurück).
pub fn start(paused: Arc<AtomicBool>, sync_now: impl Fn() -> Vec<String> + Send + Sync + 'static) {
    let _ = PAUSED.set(paused.clone());
    let obj = |p: Value| json!({ "type": "object", "properties": p });
    let mut tools = vec![
        Tool::new("get_status", "Status von fotoSync: laufender Sync/Backup, letzter Sync, Zielordner, Backups mit letztem Lauf, angeschlossener Platte, ob ein Lauf unvollständig ist und letzter Sicherung der Library-Datenbank (library_db).", obj(json!({})), true, |_| status()),
        Tool::new(
            "sync_history",
            "Verlauf der SD-Karten-Syncs (neueste zuerst): Karte, Ereignis, kopierte Dateien, Zielordner, Fehler.",
            obj(json!({ "limit": { "type": "integer", "default": 20 } })),
            true,
            sync_history,
        ),
        Tool::new(
            "backup_history",
            "Verlauf der Backups (neueste zuerst): Ergebnis, kopierte/entfernte/geprüfte Dateien, Fehler, ob der Lauf fertig wurde.",
            obj(json!({ "limit": { "type": "integer", "default": 20 } })),
            true,
            backup_history,
        ),
        Tool::new(
            "start_backup",
            "Backup jetzt starten (alle angeschlossenen Backup-Platten). Läuft schon eines, passiert nichts.",
            obj(json!({})),
            false,
            |_| {
                if backup::read_live().is_some_and(|l| l.running) {
                    return Ok(json!({ "started": false, "reason": "Es läuft bereits ein Backup" }));
                }
                std::fs::write(backup::now_request_path(), b"now")?;
                Ok(json!({ "started": true, "note": "Der Dienst startet das Backup in wenigen Sekunden; Fortschritt über get_status" }))
            },
        ),
        Tool::new(
            "cancel_backup",
            "Laufendes Backup abbrechen (es wird beim nächsten Mal fortgesetzt; nichts wird gelöscht).",
            obj(json!({})),
            false,
            |_| {
                if !backup::read_live().is_some_and(|l| l.running) {
                    return Ok(json!({ "cancelled": false, "reason": "Es läuft kein Backup" }));
                }
                std::fs::write(backup::cancel_request_path(), b"cancel")?;
                Ok(json!({ "cancelled": true }))
            },
        ),
        Tool::new(
            "sync_card_now",
            "Eingesteckte SD-Karte(n) jetzt synchronisieren (wie im Tray-Menü). Rückfragen (Karte, Ereignis, Löschen) erscheinen als Fenster beim Benutzer.",
            obj(json!({})),
            false,
            move |_| {
                let drives = sync_now();
                Ok(if drives.is_empty() { json!({ "started": false, "reason": "Keine SD-Karte mit DCIM-Ordner eingesteckt" }) } else { json!({ "started": true, "cards": drives }) })
            },
        ),
        Tool::new(
            "set_auto_sync_paused",
            "Automatischen Sync beim Einstecken einer Karte pausieren oder wieder aktivieren.",
            json!({ "type": "object", "properties": { "paused": { "type": "boolean" } }, "required": ["paused"] }),
            false,
            move |a| {
                let p = arg_bool(a, "paused").ok_or_else(|| anyhow::anyhow!("paused fehlt"))?;
                paused.store(p, Ordering::SeqCst);
                Ok(json!({ "auto_sync_paused": p }))
            },
        ),
    ];
    tools.extend(fotomcp::library::tools(fotocore::paths::library_path(), Arc::new(|| {})));
    let server = Server {
        name: "fotosync",
        version: env!("CARGO_PKG_VERSION"),
        instructions: "fotoSync: Hintergrunddienst, der SD-Karten in den Foto-Katalog kopiert und den Katalog auf externe Platten sichert. \
            Werkzeuge für Sync-/Backup-Status und -Verlauf, Backup starten/abbrechen sowie Suche und Bewertung in der Foto-Library. \
            Es werden nie Fotos gelöscht oder verschoben."
            .into(),
        tools,
    };
    fotomcp::spawn(fotomcp::PORT_FOTOSYNC, server);
}
