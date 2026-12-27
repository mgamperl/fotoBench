//! MCP-Server von fotoViewer (`http://127.0.0.1:47813/mcp`): aktuelles Bild abfragen, Bild
//! öffnen, blättern, bewerten, Ordnerinhalt auflisten, in fotoLib öffnen.
//! Läuft im ersten geöffneten fotoViewer-Fenster (weitere Fenster laufen ohne MCP).

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use eframe::egui;
use fotocore::xmp::Pick;
use fotomcp::{arg_bool, arg_i64, arg_str, Server, Tool};
use serde_json::{json, Value};

use super::{After, App, Mode};

pub(super) enum UiReq {
    Current,
    Open(String),
    Go(Value),
    Rate(Value),
    List(usize, usize),
    ToRating,
    Window(Value),
}

pub(super) fn start(ctx: egui::Context) -> fotomcp::UiBridge<UiReq> {
    let (h, bridge) = fotomcp::bridge::<UiReq>(move || ctx.request_repaint());
    let obj = |p: Value| json!({ "type": "object", "properties": p });
    let ui = |f: fn(&Value) -> UiReq| {
        let h = h.clone();
        move |a: &Value| h.call(f(a))
    };
    let tools = vec![
        Tool::new(
            "get_current",
            "Das in fotoViewer angezeigte Bild bzw. Video: Pfad, Position im Ordner, Bewertung, Ansicht (Einzelbild/Galerie).",
            obj(json!({})),
            true,
            ui(|_| UiReq::Current),
        ),
        Tool::new(
            "open_image",
            "Bild oder Video in fotoViewer öffnen (der Ordner wird zum Blättern eingelesen).",
            json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
            false,
            ui(|a| UiReq::Open(arg_str(a, "path").unwrap_or("").to_string())),
        ),
        Tool::new(
            "navigate",
            "Im Ordner blättern: delta (z. B. 1 = nächstes, -1 = vorheriges) oder index (0-basiert), oder name (Dateiname ohne Endung).",
            obj(json!({ "delta": { "type": "integer" }, "index": { "type": "integer" }, "name": { "type": "string" } })),
            false,
            ui(|a| UiReq::Go(a.clone())),
        ),
        Tool::new(
            "rate_current",
            "Das aktuelle Foto bewerten: Sterne 0–5, Markierung pick/reject/none, zum Löschen vormerken. Schreibt die XMP-Sidecar (nichts wird gelöscht).",
            obj(json!({
                "stars": { "type": "integer", "minimum": 0, "maximum": 5 },
                "pick": { "type": "string", "enum": ["pick", "reject", "none"] },
                "to_delete": { "type": "boolean" },
            })),
            false,
            ui(|a| UiReq::Rate(a.clone())),
        ),
        Tool::new(
            "list_folder",
            "Aufnahmen im aktuellen Ordner (in Anzeigereihenfolge) mit Dateien.",
            obj(json!({ "offset": { "type": "integer", "default": 0 }, "limit": { "type": "integer", "default": 200 } })),
            true,
            ui(|a| UiReq::List(arg_i64(a, "offset").unwrap_or(0).max(0) as usize, arg_i64(a, "limit").unwrap_or(200).clamp(1, 2000) as usize)),
        ),
        Tool::new(
            "set_window",
            "Fenster von fotoViewer umschalten: minimal (nur das Bild, ohne Leisten und Fensterrahmen), on_top (immer über allen anderen Fenstern). Weggelassenes bleibt, wie es ist; gibt den Stand zurück.",
            obj(json!({ "minimal": { "type": "boolean" }, "on_top": { "type": "boolean" } })),
            false,
            ui(|a| UiReq::Window(a.clone())),
        ),
        Tool::new("open_in_fotorating", "Das aktuelle Foto in fotoLib öffnen.", obj(json!({})), false, ui(|_| UiReq::ToRating)),
    ];
    let server = Server {
        name: "fotoviewer",
        version: env!("CARGO_PKG_VERSION"),
        instructions: "fotoViewer: Bild- und Videobetrachter. Aktuelles Bild abfragen, Bilder öffnen, blättern und bewerten (XMP-Sidecars). \
            Für Suche in der ganzen Foto-Library den Server von fotoLib oder fotoSync verwenden."
            .into(),
        tools,
    };
    fotomcp::spawn(fotomcp::PORT_FOTOVIEWER, server);
    bridge
}

impl App {
    pub(super) fn pump_mcp(&mut self, ctx: &egui::Context) {
        let Some(b) = &self.mcp else { return };
        for (req, reply) in b.pending() {
            let r = self.mcp_request(ctx, req);
            reply.send(r);
        }
    }

    fn group_json(&mut self, i: usize) -> Value {
        let labels = self.labels_of(i);
        let g = &self.groups[i];
        json!({
            "index": i,
            "name": g.stem,
            "path": g.primary(),
            "files": g.files,
            "video": g.is_video(),
            "rating": labels.map(|l| l.rating),
            "pick": labels.map(|l| match l.pick { Pick::Accepted => "pick", Pick::Rejected => "reject", Pick::Pending => "pending", Pick::None => "none" }),
            "to_delete": labels.map(|l| l.to_delete),
        })
    }

    fn mcp_request(&mut self, ctx: &egui::Context, req: UiReq) -> Result<Value> {
        match req {
            UiReq::Current => {
                let i = self.target_index();
                if self.groups.is_empty() {
                    return Ok(json!({ "open": false }));
                }
                Ok(json!({
                    "open": true,
                    "folder": self.dir,
                    "folder_loaded": self.folder_loaded,
                    "count": self.groups.len(),
                    "mode": if self.mode == Mode::Gallery { "gallery" } else { "single" },
                    "shown_file": self.current(),
                    "unsaved_edit": self.has_edit(),
                    "current": self.group_json(i),
                }))
            }
            UiReq::Open(path) => {
                let p = PathBuf::from(&path);
                if !p.is_file() {
                    bail!("„{path}“ gibt es nicht");
                }
                if self.has_edit() {
                    bail!("Im Fenster gibt es eine ungespeicherte Bearbeitung – erst speichern oder verwerfen");
                }
                self.set_start(p, true);
                Ok(json!({ "opened": path }))
            }
            UiReq::Go(a) => {
                if self.groups.is_empty() {
                    bail!("kein Bild offen");
                }
                let n = self.groups.len();
                let target = if let Some(name) = arg_str(&a, "name") {
                    self.groups.iter().position(|g| g.stem.eq_ignore_ascii_case(name)).ok_or_else(|| anyhow!("„{name}“ ist nicht in diesem Ordner"))?
                } else if let Some(i) = arg_i64(&a, "index") {
                    (i.max(0) as usize).min(n - 1)
                } else {
                    let d = arg_i64(&a, "delta").unwrap_or(1);
                    (self.index as i64 + d).clamp(0, n as i64 - 1) as usize
                };
                if self.has_edit() {
                    bail!("Im Fenster gibt es eine ungespeicherte Bearbeitung – erst speichern oder verwerfen");
                }
                if self.mode == Mode::Gallery {
                    self.gallery_sel = target;
                    self.gallery_scroll_to = true;
                }
                self.request(After::Go(target));
                Ok(self.group_json(target))
            }
            UiReq::Rate(a) => {
                if self.groups.is_empty() {
                    bail!("kein Bild offen");
                }
                let stars = arg_i64(&a, "stars");
                if stars.is_some_and(|s| !(0..=5).contains(&s)) {
                    bail!("stars muss 0 bis 5 sein");
                }
                let pick = match arg_str(&a, "pick") {
                    None => None,
                    Some("pick") => Some(Pick::Accepted),
                    Some("reject") => Some(Pick::Rejected),
                    Some("none") => Some(Pick::None),
                    Some(o) => bail!("pick: „{o}“ – erlaubt sind pick, reject, none"),
                };
                let del = arg_bool(&a, "to_delete");
                if stars.is_none() && pick.is_none() && del.is_none() {
                    bail!("stars, pick oder to_delete angeben");
                }
                let i = self.target_index();
                if self.groups[i].is_video() {
                    bail!("Videos werden nicht bewertet");
                }
                self.rate(|l| {
                    if let Some(s) = stars {
                        l.rating = s as u8;
                    }
                    if let Some(p) = pick {
                        l.pick = p;
                    }
                    if let Some(d) = del {
                        l.to_delete = d;
                    }
                });
                if let Some((t, _, true)) = &self.status {
                    bail!("{t}");
                }
                Ok(self.group_json(i))
            }
            UiReq::List(offset, limit) => {
                let n = self.groups.len();
                let items: Vec<Value> = (offset..n.min(offset + limit))
                    .map(|i| json!({ "index": i, "name": self.groups[i].stem, "files": self.groups[i].files }))
                    .collect();
                Ok(json!({ "folder": self.dir, "folder_loaded": self.folder_loaded, "count": n, "items": items }))
            }
            UiReq::Window(a) => {
                if let Some(on) = arg_bool(&a, "minimal") {
                    self.set_minimal(ctx, on);
                }
                if let Some(on) = arg_bool(&a, "on_top") {
                    self.set_on_top(ctx, on);
                }
                Ok(json!({ "minimal": self.minimal, "on_top": self.on_top }))
            }
            UiReq::ToRating => {
                if self.groups.is_empty() {
                    bail!("kein Bild offen");
                }
                self.open_in_rating();
                Ok(json!({ "opened": true }))
            }
        }
    }
}
