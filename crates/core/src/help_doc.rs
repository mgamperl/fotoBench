//! Hilfeseiten (eingebettetes HTML) als einfache Blöcke für die Anzeige im Programm.
//!
//! Die Seiten in `help/` nutzen nur wenige Elemente: Überschriften, Absätze, Listen, Tabellen,
//! Bilder mit Bildunterschrift, Hinweiskästen (`div.tip`) und darin `b`, `i`, `code`, `kbd`, `a`.
//! [`parse`] macht daraus [`Block`]s, die `help_window` mit egui zeichnet. Kopf, Navigation und
//! Fußzeile fallen weg; das Inhaltsverzeichnis (`aside.toc`) wird zu [`Doc::toc`].

/// Ein Textstück mit einheitlicher Auszeichnung.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub kbd: bool,
    /// Ziel eines Verweises (`href`)
    pub link: Option<String>,
}

/// Abschnitt der Seite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, id: Option<String>, spans: Vec<Span> },
    /// Absatz; `tip` = Hinweiskasten
    Para { id: Option<String>, spans: Vec<Span>, tip: bool },
    /// Listenpunkt; `depth` 0 = oberste Ebene, `marker` „•“ oder „1.“
    Item { depth: usize, marker: String, spans: Vec<Span> },
    /// Tabelle: Zeilen aus (Kopfzeile?, Zellen)
    Table { rows: Vec<(bool, Vec<Vec<Span>>)> },
    /// Bild (`src` wie im HTML, relativ zur Seite)
    Image { src: String },
    Caption(Vec<Span>),
    Pre(String),
}

/// Geparste Hilfeseite.
#[derive(Debug, Clone, Default)]
pub struct Doc {
    /// Inhaltsverzeichnis: (Verweis, Text)
    pub toc: Vec<(String, String)>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, PartialEq)]
enum Cur {
    Para { id: Option<String>, tip: bool },
    Heading { level: u8, id: Option<String> },
    Item { depth: usize, marker: String },
    Caption,
}

#[derive(Default)]
struct Parser {
    blocks: Vec<Block>,
    toc: Vec<(String, String)>,
    spans: Vec<Span>,
    cur: Option<Cur>,
    // Auszeichnung
    bold: u32,
    italic: u32,
    code: u32,
    kbd: u32,
    links: Vec<Option<String>>,
    // Listen: je Ebene (nummeriert?, Zähler)
    lists: Vec<(bool, u32)>,
    // Tabelle
    table: Option<Vec<(bool, Vec<Vec<Span>>)>>,
    row: Option<(bool, Vec<Vec<Span>>)>,
    in_cell: bool,
    // Hinweiskasten (Tiefe der offenen div)
    tip_depth: Option<usize>,
    divs: usize,
    // ausgelassene Bereiche (head, header, footer, script, style)
    skip: u32,
    // Inhaltsverzeichnis
    in_toc: bool,
    toc_link: Option<(String, String)>,
    pending_id: Option<String>,
}

impl Parser {
    fn text(&mut self, raw: &str) {
        if self.skip > 0 {
            return;
        }
        let t = collapse(&decode(raw));
        if t.is_empty() {
            return;
        }
        if let Some((_, text)) = &mut self.toc_link {
            text.push_str(&t);
            return;
        }
        if self.in_toc {
            return;
        }
        if t.trim().is_empty() && self.spans.is_empty() {
            return;
        }
        if self.cur.is_none() && !self.in_cell {
            let tip = self.tip_depth.is_some();
            self.cur = Some(Cur::Para { id: self.pending_id.take(), tip });
        }
        let span = Span {
            text: t,
            bold: self.bold > 0,
            italic: self.italic > 0,
            code: self.code > 0,
            kbd: self.kbd > 0,
            link: self.links.iter().rev().find_map(|l| l.clone()),
        };
        match self.spans.last_mut() {
            Some(last) if Span { text: String::new(), ..last.clone() } == Span { text: String::new(), ..span.clone() } => last.text.push_str(&span.text),
            _ => self.spans.push(span),
        }
    }

    /// Laufenden Block abschließen.
    fn flush(&mut self) {
        if self.in_cell {
            return;
        }
        let spans = trim_spans(std::mem::take(&mut self.spans));
        let Some(cur) = self.cur.take() else { return };
        if spans.is_empty() {
            return;
        }
        self.blocks.push(match cur {
            Cur::Para { id, tip } => Block::Para { id, spans, tip },
            Cur::Heading { level, id } => Block::Heading { level, id, spans },
            Cur::Item { depth, marker } => Block::Item { depth, marker, spans },
            Cur::Caption => Block::Caption(spans),
        });
    }

    fn open(&mut self, name: &str, attrs: &str) {
        if matches!(name, "head" | "header" | "footer" | "script" | "style" | "title") {
            self.skip += 1;
            return;
        }
        if self.skip > 0 {
            return;
        }
        if name == "aside" {
            self.in_toc = true;
            return;
        }
        if self.in_toc {
            if name == "a"
                && let Some(h) = attr(attrs, "href")
            {
                self.toc_link = Some((h, String::new()));
            }
            return;
        }
        match name {
            "p" | "h1" | "h2" | "h3" | "h4" | "figcaption" => {
                self.flush();
                let id = attr(attrs, "id").or_else(|| self.pending_id.take());
                self.cur = Some(match name {
                    "p" => Cur::Para { id, tip: self.tip_depth.is_some() || class_has(attrs, "tip") },
                    "figcaption" => Cur::Caption,
                    h => Cur::Heading { level: h[1..].parse().unwrap_or(2), id },
                });
            }
            "div" => {
                self.flush();
                self.divs += 1;
                if class_has(attrs, "tip") && self.tip_depth.is_none() {
                    self.tip_depth = Some(self.divs);
                }
                if let Some(id) = attr(attrs, "id") {
                    self.pending_id = Some(id);
                }
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.push((name == "ol", 0));
            }
            "li" => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some((true, n)) => {
                        *n += 1;
                        format!("{n}.")
                    }
                    _ => "•".to_string(),
                };
                self.cur = Some(Cur::Item { depth, marker });
            }
            "table" => {
                self.flush();
                self.table = Some(Vec::new());
            }
            "tr" => self.row = Some((false, Vec::new())),
            "td" | "th" => {
                self.spans.clear();
                self.in_cell = true;
                if name == "th"
                    && let Some(r) = &mut self.row
                {
                    r.0 = true;
                }
            }
            "img" => {
                self.flush();
                if let Some(src) = attr(attrs, "src") {
                    self.blocks.push(Block::Image { src });
                }
            }
            "br" => self.text("\n"),
            "b" | "strong" => self.bold += 1,
            "i" | "em" => self.italic += 1,
            "code" => self.code += 1,
            "kbd" => self.kbd += 1,
            "a" => self.links.push(attr(attrs, "href")),
            _ => {
                if let Some(id) = attr(attrs, "id")
                    && matches!(name, "section" | "figure")
                {
                    self.pending_id = Some(id);
                }
            }
        }
    }

    fn close(&mut self, name: &str) {
        if matches!(name, "head" | "header" | "footer" | "script" | "style" | "title") {
            self.skip = self.skip.saturating_sub(1);
            return;
        }
        if self.skip > 0 {
            return;
        }
        if name == "aside" {
            self.in_toc = false;
            self.toc_link = None;
            return;
        }
        if self.in_toc {
            if name == "a"
                && let Some((h, t)) = self.toc_link.take()
            {
                self.toc.push((h, t.trim().to_string()));
            }
            return;
        }
        match name {
            "p" | "h1" | "h2" | "h3" | "h4" | "figcaption" | "li" => self.flush(),
            "div" => {
                self.flush();
                if self.tip_depth == Some(self.divs) {
                    self.tip_depth = None;
                }
                self.divs = self.divs.saturating_sub(1);
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.pop();
            }
            "td" | "th" => {
                self.in_cell = false;
                let cell = trim_spans(std::mem::take(&mut self.spans));
                if let Some(r) = &mut self.row {
                    r.1.push(cell);
                }
            }
            "tr" => {
                if let (Some(t), Some(r)) = (&mut self.table, self.row.take()) {
                    t.push(r);
                }
            }
            "table" => {
                if let Some(rows) = self.table.take()
                    && !rows.is_empty()
                {
                    self.blocks.push(Block::Table { rows });
                }
            }
            "b" | "strong" => self.bold = self.bold.saturating_sub(1),
            "i" | "em" => self.italic = self.italic.saturating_sub(1),
            "code" => self.code = self.code.saturating_sub(1),
            "kbd" => self.kbd = self.kbd.saturating_sub(1),
            "a" => {
                self.links.pop();
            }
            _ => {}
        }
    }
}

/// HTML einer Hilfeseite zerlegen.
pub fn parse(html: &str) -> Doc {
    let mut p = Parser::default();
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        p.text(&rest[..lt]);
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map(|i| &after[i + 3..]).unwrap_or("");
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        let closing = tag.starts_with('/');
        let tag = tag.trim_start_matches('/').trim_end_matches('/');
        let (name, attrs) = tag.split_once(|c: char| c.is_whitespace()).unwrap_or((tag, ""));
        let name = name.to_ascii_lowercase();
        if name == "pre" && !closing {
            // vorformatierten Text roh übernehmen
            let end = rest.find("</pre>").unwrap_or(rest.len());
            let raw = strip_tags(&rest[..end]);
            p.flush();
            if p.skip == 0 {
                p.blocks.push(Block::Pre(decode(&raw).trim_matches('\n').to_string()));
            }
            rest = rest.get(end + 6..).unwrap_or("");
            continue;
        }
        if closing {
            p.close(&name);
        } else {
            p.open(&name, attrs);
        }
    }
    p.text(rest);
    p.flush();
    // Seite ohne eigenes Inhaltsverzeichnis: die Kapitelüberschriften nehmen
    if p.toc.is_empty() {
        p.toc = p
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Heading { level: 2 | 3, id: Some(id), spans } => Some((format!("#{id}"), plain(spans))),
                _ => None,
            })
            .collect();
    }
    Doc { toc: p.toc, blocks: p.blocks }
}

/// Wert eines Attributs (`name="…"`).
fn attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(i) = rest.find(name) {
        let before_ok = i == 0 || rest[..i].ends_with(|c: char| c.is_whitespace());
        let after = rest[i + name.len()..].trim_start();
        if before_ok && let Some(v) = after.strip_prefix('=') {
            let v = v.trim_start();
            let q = v.chars().next()?;
            if q == '"' || q == '\'' {
                return v[1..].find(q).map(|end| decode(&v[1..1 + end]));
            }
            return Some(v.split_whitespace().next().unwrap_or("").to_string());
        }
        rest = &rest[i + name.len()..];
    }
    None
}

fn class_has(attrs: &str, class: &str) -> bool {
    attr(attrs, "class").is_some_and(|c| c.split_whitespace().any(|x| x == class))
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in s.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

/// Whitespace zu einzelnen Leerzeichen zusammenfassen (Zeilenumbrüche aus `<br>` bleiben).
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c == '\n' && s == "\n" {
            return "\n".into();
        }
        if c.is_whitespace() && c != '\u{a0}' {
            space = true;
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(c);
        }
    }
    if space {
        out.push(' ');
    }
    out
}

/// Die in den Hilfeseiten vorkommenden Zeichenreferenzen auflösen.
fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "hellip" => Some('…'),
            "rarr" => Some('→'),
            "larr" => Some('←'),
            "uarr" => Some('↑'),
            "darr" => Some('↓'),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Leerraum am Anfang und Ende eines Blocks entfernen, leere Stücke weglassen.
fn trim_spans(mut spans: Vec<Span>) -> Vec<Span> {
    if let Some(first) = spans.first_mut() {
        first.text = first.text.trim_start().to_string();
    }
    if let Some(last) = spans.last_mut() {
        last.text = last.text.trim_end().to_string();
    }
    spans.retain(|s| !s.text.is_empty());
    spans
}

/// Verweis `target` von der Seite `from` aus auflösen (beide relativ zum Hilfe-Ordner, mit `/`).
pub fn resolve(from: &str, target: &str) -> String {
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Text eines Blocks ohne Auszeichnung (für Tests und Suche).
pub fn plain(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_structure() {
        let html = r##"<html><head><title>X</title></head><body>
<header><nav><a href="index.html">Überblick</a></nav></header>
<aside class="toc"><a href="#a">Kapitel A</a> <a href="#b">B &amp; C</a></aside>
<h1>Titel</h1>
<p class="lead">Ein <b>fetter</b> Text mit <kbd>Strg</kbd>+<kbd>O</kbd> und
<a href="fotosync.html#backup">Verweis</a>.</p>
<h2 id="a">Kapitel A</h2>
<ul><li>Eins</li><li>Zwei<ul><li>Zwei-a</li></ul></li></ul>
<ol><li>erst</li><li>dann</li></ol>
<div class="tip">Hinweis &ndash; wichtig</div>
<figure><img src="img/x.jpg" alt="x"><figcaption>Unterschrift</figcaption></figure>
<table><tr><th>Taste</th><th>Wirkung</th></tr><tr><td><kbd>F1</kbd></td><td>Hilfe</td></tr></table>
<footer>Fuß</footer></body></html>"##;
        let d = parse(html);
        assert_eq!(d.toc, vec![("#a".to_string(), "Kapitel A".to_string()), ("#b".to_string(), "B & C".to_string())]);
        let b = &d.blocks;
        assert!(matches!(&b[0], Block::Heading { level: 1, spans, .. } if plain(spans) == "Titel"));
        let Block::Para { spans, tip: false, .. } = &b[1] else { panic!("{:?}", b[1]) };
        assert_eq!(plain(spans), "Ein fetter Text mit Strg+O und Verweis.");
        assert!(spans.iter().any(|s| s.bold && s.text == "fetter"));
        assert!(spans.iter().any(|s| s.kbd && s.text == "Strg"));
        assert!(spans.iter().any(|s| s.link.as_deref() == Some("fotosync.html#backup") && s.text == "Verweis"));
        assert!(matches!(&b[2], Block::Heading { level: 2, id: Some(id), .. } if id == "a"));
        let items: Vec<(usize, String, String)> = b
            .iter()
            .filter_map(|x| match x {
                Block::Item { depth, marker, spans } => Some((*depth, marker.clone(), plain(spans))),
                _ => None,
            })
            .collect();
        assert_eq!(
            items,
            vec![
                (0, "•".into(), "Eins".into()),
                (0, "•".into(), "Zwei".into()),
                (1, "•".into(), "Zwei-a".into()),
                (0, "1.".into(), "erst".into()),
                (0, "2.".into(), "dann".into())
            ]
        );
        assert!(b.iter().any(|x| matches!(x, Block::Para { tip: true, spans, .. } if plain(spans) == "Hinweis – wichtig")));
        assert!(b.iter().any(|x| matches!(x, Block::Image { src } if src == "img/x.jpg")));
        assert!(b.iter().any(|x| matches!(x, Block::Caption(s) if plain(s) == "Unterschrift")));
        let Some(Block::Table { rows }) = b.iter().find(|x| matches!(x, Block::Table { .. })) else { panic!() };
        assert_eq!(rows.len(), 2);
        assert!(rows[0].0 && !rows[1].0);
        assert_eq!(plain(&rows[1].1[0]), "F1");
        // Kopf, Navigation und Fuß fehlen
        assert!(!b.iter().any(|x| matches!(x, Block::Para { spans, .. } if plain(spans).contains("Fuß") || plain(spans).contains("Überblick"))));
    }

    #[test]
    fn all_help_pages_parse() {
        for (name, data) in crate::help::files().iter().filter(|(n, _)| n.ends_with(".html")) {
            let d = parse(std::str::from_utf8(data).unwrap());
            assert!(d.blocks.len() > 5, "{name}: zu wenig Inhalt");
            assert!(!d.toc.is_empty(), "{name}: kein Inhaltsverzeichnis");
            for b in &d.blocks {
                if let Block::Para { spans, .. } | Block::Item { spans, .. } = b {
                    let t = plain(spans);
                    assert!(!t.contains("</") && !t.contains("<b>") && !t.contains("<a "), "{name}: Tag im Text: {t}");
                }
            }
        }
        assert_eq!(resolve("en/fotosync.html", "../img/a.jpg"), "img/a.jpg");
        assert_eq!(resolve("en/index.html", "fotorating.html"), "en/fotorating.html");
    }
}
