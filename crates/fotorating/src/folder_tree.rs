//! Ordnerbaum für die Seitenleiste: aus der flachen Ordnerliste der Library
//! (nur Ordner mit Fotos) wird eine Hierarchie mit Zwischenordnern.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use fotocore::os::SEP;

use crate::db::FolderInfo;

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub path: PathBuf,
    /// Angezeigter Name (bei zusammengefasster Wurzel mehrere Ebenen, z. B. `D:\Fotos\Catalog`).
    pub name: String,
    /// Fotos direkt in diesem Ordner (0 = reiner Zwischenordner).
    pub own: i64,
    /// Fotos in diesem Ordner und allen Unterordnern.
    pub total: i64,
    /// Neueste zuerst (absteigend nach Name, passend zu `yyyy`/`mm`/`yyyymmdd`).
    pub children: Vec<Node>,
}

/// Schlüssel für Aufklapp-/Favoritenlisten (Groß-/Kleinschreibung egal).
pub fn key(p: &std::path::Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

#[derive(Default)]
struct Trie {
    name: String,
    own: i64,
    kids: BTreeMap<String, Trie>,
}

pub fn build(folders: &[FolderInfo]) -> Vec<Node> {
    let mut root = Trie::default();
    for f in folders {
        let s = fotocore::os::native_seps(&f.path.to_string_lossy());
        let mut t = &mut root;
        for part in s.trim_end_matches(SEP).split(SEP).filter(|p| !p.is_empty()) {
            t = t.kids.entry(part.to_lowercase()).or_insert_with(|| Trie { name: part.to_string(), ..Default::default() });
        }
        t.own += f.groups;
    }
    let mut out: Vec<Node> = root.kids.into_values().rev().map(|t| convert(t, "")).collect();
    // Gemeinsamen Anfang zusammenfassen (D: → Fotos → Fuji XT5 → Catalog wird eine Zeile)
    for n in &mut out {
        while n.own == 0 && n.children.len() == 1 {
            let c = n.children.remove(0);
            n.name = format!("{}{SEP}{}", n.name, c.name);
            n.path = c.path;
            n.own = c.own;
            n.children = c.children;
        }
    }
    out
}

fn convert(t: Trie, parent: &str) -> Node {
    // macOS/Linux: die oberste Ebene hängt unter `/`
    let path = if !parent.is_empty() {
        format!("{parent}{SEP}{}", t.name)
    } else if cfg!(windows) {
        t.name.clone()
    } else {
        format!("{SEP}{}", t.name)
    };
    let children: Vec<Node> = t.kids.into_values().rev().map(|k| convert(k, &path)).collect();
    let total = t.own + children.iter().map(|c| c.total).sum::<i64>();
    // Laufwerk allein („D:“) als „D:\“
    let p = if path.ends_with(':') { format!("{path}\\") } else { path };
    Node { path: PathBuf::from(p), name: t.name, own: t.own, total, children }
}

/// Eine sichtbare Zeile des Baums.
#[derive(Debug, Clone)]
pub struct Row {
    pub depth: usize,
    pub path: PathBuf,
    pub name: String,
    /// Aufnahmen samt Unterordnern
    pub total: i64,
    pub has_children: bool,
    pub open: bool,
}

/// Sichtbare Zeilen (aufgeklappte Knoten zeigen ihre Kinder).
pub fn rows(nodes: &[Node], expanded: &HashSet<String>) -> Vec<Row> {
    rows_with(nodes, expanded, "")
}

/// Präfix für die Aufklapp-Schlüssel der Favoriten-Wurzeln (unabhängig vom Hauptbaum).
pub const FAV_PREFIX: &str = "fav:";

/// Wie [`rows`], die Aufklapp-Schlüssel tragen aber `prefix` (z. B. [`FAV_PREFIX`]).
pub fn rows_with(nodes: &[Node], expanded: &HashSet<String>, prefix: &str) -> Vec<Row> {
    fn walk(n: &Node, depth: usize, expanded: &HashSet<String>, prefix: &str, out: &mut Vec<Row>) {
        let open = expanded.contains(&format!("{prefix}{}", key(&n.path)));
        out.push(Row {
            depth,
            path: n.path.clone(),
            name: n.name.clone(),
            total: n.total,
            has_children: !n.children.is_empty(),
            open,
        });
        if open {
            for c in &n.children {
                walk(c, depth + 1, expanded, prefix, out);
            }
        }
    }
    let mut out = Vec::new();
    for n in nodes {
        walk(n, 0, expanded, prefix, &mut out);
    }
    out
}

/// Sucht einen Knoten.
pub fn find<'a>(nodes: &'a [Node], path: &std::path::Path) -> Option<&'a Node> {
    let k = key(path);
    for n in nodes {
        if key(&n.path) == k {
            return Some(n);
        }
        if k.starts_with(&format!("{}\\", key(&n.path))) {
            if let Some(f) = find(&n.children, path) {
                return Some(f);
            }
        }
    }
    None
}

/// Schlüssel aller Knoten mit Unterordnern unterhalb (einschließlich) `n`.
pub fn all_parents(n: &Node, out: &mut Vec<String>) {
    if !n.children.is_empty() {
        out.push(key(&n.path));
        for c in &n.children {
            all_parents(c, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &str, n: i64) -> FolderInfo {
        FolderInfo { path: PathBuf::from(p), groups: n }
    }

    #[test]
    fn builds_hierarchy() {
        let c = r"D:\Fotos\Fuji XT5\Catalog";
        let tree = build(&[
            f(&format!(r"{c}\2025\12\20251224_Weihnachten"), 10),
            f(&format!(r"{c}\2026\11\20261101"), 5),
            f(&format!(r"{c}\2026\12\20261206"), 7),
            f(&format!(r"{c}\2026\12\20261207"), 1),
        ]);
        assert_eq!(tree.len(), 1);
        let root = &tree[0];
        assert_eq!(root.name, c);
        assert_eq!(root.path, PathBuf::from(c));
        assert_eq!(root.total, 23);
        // neueste Jahre zuerst
        assert_eq!(root.children.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["2026", "2025"]);
        let y26 = &root.children[0];
        assert_eq!(y26.total, 13);
        assert_eq!(y26.children[0].name, "12");
        assert_eq!(y26.children[0].children[0].name, "20261207");

        let mut exp = HashSet::new();
        assert_eq!(rows(&tree, &exp).len(), 1);
        exp.insert(key(&root.path));
        exp.insert(key(&y26.path));
        let r = rows(&tree, &exp);
        assert_eq!(r.iter().map(|r| (r.depth, r.name.as_str())).collect::<Vec<_>>(), [(0, c), (1, "2026"), (2, "12"), (2, "11"), (1, "2025")]);
        assert_eq!(find(&tree, &PathBuf::from(format!(r"{c}\2026\12"))).unwrap().total, 8);
        let mut all = Vec::new();
        all_parents(root, &mut all);
        assert_eq!(all.len(), 6);
    }

    #[test]
    fn several_roots_and_drive() {
        let tree = build(&[f(r"E:\Bilder", 3), f(r"D:\Fotos\A", 1), f(r"D:\Fotos\B", 2)]);
        assert_eq!(tree.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), [r"E:\Bilder", r"D:\Fotos"]);
        assert_eq!(tree[0].own, 3);
        assert_eq!(tree[1].children.len(), 2);
    }
}
