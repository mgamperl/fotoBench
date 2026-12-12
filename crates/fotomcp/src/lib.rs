//! Eingebauter MCP-Server (Model Context Protocol) für fotoSync, fotoLib und fotoViewer.
//!
//! * Transport: „Streamable HTTP“ ohne Sitzungen – `POST /mcp` mit JSON-RPC, Antwort als JSON.
//!   Nur auf `127.0.0.1`; Anfragen mit fremdem `Origin` (Webseiten im Browser) werden abgewiesen.
//! * Werkzeuge ([`Tool`]) laufen im Server-Thread. Was das offene Fenster betrifft, geht über
//!   [`bridge`] an die Oberfläche und wartet dort auf die Antwort.
//! * [`library`]: gemeinsame Werkzeuge für die Foto-Library (Suche, Bewertungen, Alben …).
//!
//! In Claude Code z. B.: `claude mcp add --transport http fotorating http://127.0.0.1:47812/mcp`

pub mod library;

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// Feste Ports der Programme.
pub const PORT_FOTOSYNC: u16 = 47811;
pub const PORT_FOTORATING: u16 = 47812;
pub const PORT_FOTOVIEWER: u16 = 47813;

/// Unterstützte Protokollversionen (neueste zuerst).
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub type Handler = Box<dyn Fn(&Value) -> Result<Value> + Send + Sync>;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON-Schema der Argumente (`{"type":"object", ...}`)
    pub schema: Value,
    /// Ändert nichts (nur lesen)
    pub read_only: bool,
    pub run: Handler,
}

impl Tool {
    pub fn new(name: &'static str, description: &'static str, schema: Value, read_only: bool, run: impl Fn(&Value) -> Result<Value> + Send + Sync + 'static) -> Tool {
        Tool { name, description, schema, read_only, run: Box::new(run) }
    }
}

pub struct Server {
    pub name: &'static str,
    pub version: &'static str,
    pub instructions: String,
    pub tools: Vec<Tool>,
}

impl Server {
    /// Bearbeitet eine JSON-RPC-Nachricht (oder einen Stapel). `None` = keine Antwort (Benachrichtigung).
    pub fn handle(&self, msg: &Value) -> Option<Value> {
        if let Some(batch) = msg.as_array() {
            let out: Vec<Value> = batch.iter().filter_map(|m| self.handle_one(m)).collect();
            return (!out.is_empty()).then(|| Value::Array(out));
        }
        self.handle_one(msg)
    }

    fn handle_one(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let Some(id) = id else {
            // Benachrichtigung (notifications/initialized …) oder Antwort des Clients
            return None;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let wanted = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(VERSIONS[0]);
                let version = VERSIONS.iter().find(|v| **v == wanted).copied().unwrap_or(VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": self.name, "version": self.version },
                    "instructions": self.instructions,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools.iter().map(|t| json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.schema,
                "annotations": { "readOnlyHint": t.read_only, "destructiveHint": false, "openWorldHint": false },
            })).collect::<Vec<_>>() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match self.tools.iter().find(|t| t.name == name) {
                    None => Err((-32602, format!("Unbekanntes Werkzeug: {name}"))),
                    Some(t) => {
                        log::info!("MCP {}: {name}", self.name);
                        // Fehler eines Werkzeugs sind Ergebnisse (isError), keine Protokollfehler
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (t.run)(&args)))
                            .unwrap_or_else(|_| Err(anyhow!("interner Fehler im Werkzeug")));
                        Ok(match r {
                            Ok(v) => {
                                let text = if let Some(s) = v.as_str() { s.to_string() } else { serde_json::to_string_pretty(&v).unwrap_or_default() };
                                let mut res = json!({ "content": [{ "type": "text", "text": text }], "isError": false });
                                if v.is_object() {
                                    res["structuredContent"] = v;
                                }
                                res
                            }
                            Err(e) => {
                                log::warn!("MCP {}: {name}: {e:#}", self.name);
                                json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true })
                            }
                        })
                    }
                }
            }
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err((-32601, format!("Methode nicht unterstützt: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, m)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": m } }),
        })
    }
}

/// Startet den Server in einem eigenen Thread. Ist der Port belegt (z. B. zweites
/// fotoViewer-Fenster) oder läuft der Testmodus, läuft dieses Programm ohne MCP weiter.
pub fn spawn(port: u16, server: Server) -> bool {
    // Testmodus: die Ports gehören den echten Programmen
    if fotocore::testmode::active() {
        log::info!("MCP {}: Testmodus – ohne MCP-Server", server.name);
        return false;
    }
    let http = match tiny_http::Server::http(("127.0.0.1", port)) {
        Ok(s) => s,
        Err(e) => {
            log::info!("MCP {}: Port {port} nicht verfügbar ({e}) – ohne MCP-Server", server.name);
            return false;
        }
    };
    log::info!("MCP {}: http://127.0.0.1:{port}/mcp", server.name);
    let server = Arc::new(server);
    std::thread::Builder::new()
        .name(format!("mcp-{}", server.name))
        .spawn(move || {
            for req in http.incoming_requests() {
                // jede Anfrage in eigenem Thread: ein langsames Werkzeug blockiert nicht den Rest
                let server = server.clone();
                std::thread::spawn(move || serve(&server, req));
            }
        })
        .is_ok()
}

fn header<'a>(req: &'a tiny_http::Request, name: &str) -> Option<&'a str> {
    req.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str())
}

/// Erlaubter `Origin`: keiner (normale MCP-Clients) oder localhost.
fn origin_ok(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => {
            let host = o.split("://").nth(1).unwrap_or(o);
            let host = host.split([':', '/']).next().unwrap_or("");
            matches!(host, "localhost" | "127.0.0.1" | "[::1]")
        }
    }
}

fn serve(server: &Server, mut req: tiny_http::Request) {
    let respond = |req: tiny_http::Request, code: u16, body: String| {
        let mut r = tiny_http::Response::from_string(body).with_status_code(code);
        if let Ok(h) = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]) {
            r.add_header(h);
        }
        let _ = req.respond(r);
    };
    if !origin_ok(header(&req, "Origin")) {
        return respond(req, 403, r#"{"error":"Origin nicht erlaubt"}"#.into());
    }
    let path = req.url().split('?').next().unwrap_or("").to_string();
    if path != "/mcp" && path != "/" {
        return respond(req, 404, r#"{"error":"nur /mcp"}"#.into());
    }
    match req.method() {
        tiny_http::Method::Post => {}
        // kein Server-Push (SSE) und keine Sitzungen
        _ => return respond(req, 405, String::new()),
    }
    if !header(&req, "Content-Type").is_some_and(|c| c.to_ascii_lowercase().contains("application/json")) {
        return respond(req, 415, r#"{"error":"Content-Type application/json erwartet"}"#.into());
    }
    let mut body = String::new();
    if std::io::Read::read_to_string(&mut req.as_reader(), &mut body).is_err() {
        return respond(req, 400, String::new());
    }
    let msg: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            let err = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("JSON: {e}") } });
            return respond(req, 400, err.to_string());
        }
    };
    match server.handle(&msg) {
        Some(out) => respond(req, 200, out.to_string()),
        None => respond(req, 202, String::new()),
    }
}

// ---------------------------------------------------------------------------
// Brücke zur Oberfläche
// ---------------------------------------------------------------------------

/// Antwortkanal einer Anfrage an die Oberfläche.
pub struct Reply(Sender<Result<Value>>);

impl Reply {
    pub fn send(self, r: Result<Value>) {
        let _ = self.0.send(r);
    }
}

/// Seite des Servers: schickt Anfragen an die Oberfläche und wartet auf die Antwort.
pub struct UiHandle<R> {
    tx: Sender<(R, Reply)>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl<R> Clone for UiHandle<R> {
    fn clone(&self) -> Self {
        UiHandle { tx: self.tx.clone(), wake: self.wake.clone() }
    }
}

impl<R: Send + 'static> UiHandle<R> {
    pub fn call(&self, req: R) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.tx.send((req, Reply(tx))).map_err(|_| anyhow!("Programm wird beendet"))?;
        (self.wake)();
        match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(r) => r,
            Err(_) => Err(anyhow!("Die Oberfläche antwortet nicht (Dialog offen oder beschäftigt?)")),
        }
    }
}

/// Seite der Oberfläche: jeden Frame [`UiBridge::pending`] abholen und beantworten.
pub struct UiBridge<R> {
    rx: Receiver<(R, Reply)>,
}

impl<R> UiBridge<R> {
    pub fn pending(&self) -> Vec<(R, Reply)> {
        self.rx.try_iter().collect()
    }
}

/// `wake` weckt die Oberfläche (z. B. `ctx.request_repaint()`).
pub fn bridge<R>(wake: impl Fn() + Send + Sync + 'static) -> (UiHandle<R>, UiBridge<R>) {
    let (tx, rx) = mpsc::channel();
    (UiHandle { tx, wake: Arc::new(wake) }, UiBridge { rx })
}

// ---------------------------------------------------------------------------
// Hilfen für Argumente
// ---------------------------------------------------------------------------

pub fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

pub fn arg_i64(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
}

pub fn arg_bool(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(Value::as_bool)
}

pub fn arg_strings(a: &Value, k: &str) -> Vec<String> {
    match a.get(k) {
        Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
        _ => Vec::new(),
    }
}

pub fn need_str<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    arg_str(a, k).ok_or_else(|| anyhow!("Argument „{k}“ fehlt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            name: "test",
            version: "1",
            instructions: "Hallo".into(),
            tools: vec![
                Tool::new("echo", "gibt zurück", json!({"type":"object"}), true, |a| Ok(json!({ "got": a }))),
                Tool::new("fail", "scheitert", json!({"type":"object"}), false, |_| Err(anyhow!("kaputt"))),
            ],
        }
    }

    #[test]
    fn protocol() {
        let s = server();
        let init = s.handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "test");
        assert!(s.handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let list = s.handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 2);
        assert_eq!(list["result"]["tools"][0]["annotations"]["readOnlyHint"], true);
        let call = s.handle(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"x":1}}})).unwrap();
        assert_eq!(call["result"]["structuredContent"]["got"]["x"], 1);
        let fail = s.handle(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fail"}})).unwrap();
        assert_eq!(fail["result"]["isError"], true);
        let unknown = s.handle(&json!({"jsonrpc":"2.0","id":5,"method":"nope"})).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let batch = s.handle(&json!([{"jsonrpc":"2.0","id":6,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/x"}])).unwrap();
        assert_eq!(batch.as_array().unwrap().len(), 1);
    }

    #[test]
    fn origins() {
        assert!(origin_ok(None));
        assert!(origin_ok(Some("http://localhost:3000")));
        assert!(origin_ok(Some("http://127.0.0.1")));
        assert!(!origin_ok(Some("https://evil.example")));
        assert!(!origin_ok(Some("http://localhost.evil.example")));
    }

    #[test]
    fn http_roundtrip() {
        // freien Port suchen
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(spawn(port, server()));
        let post = |body: &str, origin: Option<&str>| -> String {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let o = origin.map(|o| format!("Origin: {o}\r\n")).unwrap_or_default();
            write!(s, "POST /mcp HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n{o}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let r = post(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, None);
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        assert!(r.contains(r#""result":{}"#));
        assert!(post(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, Some("https://evil.example")).starts_with("HTTP/1.1 403"));
        assert!(post(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, None).starts_with("HTTP/1.1 202"));
    }

    #[test]
    fn ui_bridge() {
        let (h, b) = bridge::<u32>(|| {});
        let t = std::thread::spawn(move || h.call(41));
        loop {
            let p = b.pending();
            if let Some((n, reply)) = p.into_iter().next() {
                reply.send(Ok(json!(n + 1)));
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(t.join().unwrap().unwrap(), json!(42));
    }
}
