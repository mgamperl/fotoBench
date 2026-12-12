//! Gemeinsame Speicherorte – die eine Stelle, über die alle Programme (fotoSync, fotoLib,
//! fotoViewer, MCP) ihre Pfade finden.
//!
//! Fest bleiben der Konfigurationsordner [`app_dir`] (`%APPDATA%\fotoSync`) mit
//! Einstellungen, Lock- und Anforderungsdateien sowie [`local_dir`] für Arbeitsdateien –
//! dort finden sich die Prozesse gegenseitig. Verlegbar sind die Ordner aus [`Kind`]:
//! Library-Datenbank, Vorschau-Cache, Modelle, Protokolle. Abweichungen vom Standard stehen in
//! `%APPDATA%\fotoSync\paths.toml` ([`PathConfig`]); fehlt ein Eintrag, gilt der Standard.
//!
//! Die Datei wird höchstens alle zwei Sekunden neu geprüft (Änderungszeit), damit laufende
//! Programme einen geänderten Cache- oder Modellordner ohne Neustart übernehmen. Die
//! Datenbank zieht dagegen nur bei beendeten Programmen um (siehe `relocate`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Dateiname der Library-Datenbank in ihrem Ordner.
pub const LIBRARY_FILE: &str = "library.sqlite";

/// `%APPDATA%\fotoSync` – Konfiguration, Lock- und Anforderungsdateien (fest, nicht verlegbar).
pub fn app_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("fotoSync")
}

/// `%LOCALAPPDATA%\fotoSync` – Arbeitsdateien dieses Rechners (Updates), fest.
pub fn local_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(app_dir).join("fotoSync")
}

/// Verlegbare Speicherorte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Ordner der Library-Datenbank (`library.sqlite` samt `-wal`/`-shm`).
    Library,
    /// Vorschau-Cache (Miniaturen, Bildschirmvorschauen, Gesichtsausschnitte) – jederzeit neu erzeugbar.
    Previews,
    /// Modelle für Gesichtserkennung und KI-Bewertung (werden bei Bedarf geladen).
    Models,
    /// Protokolle (Programm-Logs, Umbenennen-/Umsortieren-Listen).
    Logs,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Library, Kind::Previews, Kind::Models, Kind::Logs];

    /// Name für Oberfläche und MCP (in der Oberflächensprache).
    pub fn label(self) -> &'static str {
        match self {
            Kind::Library => crate::tr!("Datenbank (Library)"),
            Kind::Previews => crate::tr!("Vorschau-Cache"),
            Kind::Models => crate::tr!("Modelle (Gesichter, KI-Bewertung)"),
            Kind::Logs => crate::tr!("Protokolle"),
        }
    }

    /// Schlüssel in `paths.toml` und MCP.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Library => "library",
            Kind::Previews => "previews",
            Kind::Models => "models",
            Kind::Logs => "logs",
        }
    }
}

/// Standardordner (wie vor der Einstellung).
pub fn default_dir(kind: Kind) -> PathBuf {
    default_dir_in(kind, &app_dir(), &local_dir())
}

fn default_dir_in(kind: Kind, app: &Path, local: &Path) -> PathBuf {
    match kind {
        Kind::Library => app.to_path_buf(),
        Kind::Previews => local.join("previews"),
        Kind::Models => app.join("models"),
        Kind::Logs => app.join("logs"),
    }
}

/// Inhalt von `paths.toml`: nur abweichende Ordner (absolut).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PathConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previews: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<PathBuf>,
    /// Vorgemerkter Umzug der Datenbank, ausgeführt beim nächsten Start von fotoLib, bevor sie
    /// die Datenbank öffnet (siehe `relocate::run_pending_library_move`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_library_move: Option<PendingMove>,
}

/// Vorgemerkter Datenbank-Umzug.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingMove {
    /// Neuer Ordner (leer/`None` in `to` gibt es nicht: Zurück zum Standard = dessen Pfad).
    pub to: PathBuf,
    /// Liegt am Ziel schon eine Datenbank, diese verwenden statt zu kopieren.
    #[serde(default)]
    pub use_existing: bool,
    /// fotoSync lief vorher und wurde für den Umzug beendet – danach wieder starten.
    #[serde(default)]
    pub restart_fotosync: bool,
}

impl PathConfig {
    /// Eingetragener Ordner (ohne Standard).
    pub fn get(&self, kind: Kind) -> Option<&PathBuf> {
        match kind {
            Kind::Library => self.library.as_ref(),
            Kind::Previews => self.previews.as_ref(),
            Kind::Models => self.models.as_ref(),
            Kind::Logs => self.logs.as_ref(),
        }
    }

    /// Ordner eintragen; der Standardordner (oder leer) entfernt den Eintrag.
    pub fn set(&mut self, kind: Kind, dir: Option<PathBuf>, default: &Path) {
        let dir = dir.filter(|d| !d.as_os_str().is_empty() && !same_path(d, default));
        match kind {
            Kind::Library => self.library = dir,
            Kind::Previews => self.previews = dir,
            Kind::Models => self.models = dir,
            Kind::Logs => self.logs = dir,
        }
    }

    /// Gültiger Ordner: eingetragen und absolut, sonst `default`.
    pub fn resolve(&self, kind: Kind, default: PathBuf) -> PathBuf {
        match self.get(kind) {
            Some(p) if p.is_absolute() => p.clone(),
            _ => default,
        }
    }

    pub fn parse(text: &str) -> Result<PathConfig> {
        toml::from_str(text).context("paths.toml lesen")
    }

    pub fn load_from(file: &Path) -> PathConfig {
        match std::fs::read_to_string(file) {
            Ok(t) => PathConfig::parse(&t).unwrap_or_else(|e| {
                log::warn!("{}: {e:#} – es gelten die Standardordner", file.display());
                PathConfig::default()
            }),
            Err(_) => PathConfig::default(),
        }
    }

    /// Schreibt die Datei über eine Zwischendatei (nie halb geschrieben).
    pub fn save_to(&self, file: &Path) -> Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
        }
        let text = toml::to_string_pretty(self).context("paths.toml schreiben")?;
        let tmp = file.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("{} schreiben", tmp.display()))?;
        std::fs::rename(&tmp, file).with_context(|| format!("{} schreiben", file.display()))?;
        Ok(())
    }
}

/// Gleicher Pfad (ohne Groß-/Kleinschreibung unter Windows, ohne abschließenden Trenner).
pub fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
        if cfg!(windows) { s.replace('/', "\\").to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

/// `%APPDATA%\fotoSync\paths.toml`
pub fn config_file() -> PathBuf {
    app_dir().join("paths.toml")
}

struct Cache {
    checked: Instant,
    mtime: Option<SystemTime>,
    cfg: PathConfig,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// Aktuelle Pfad-Konfiguration (zwischengespeichert, Datei höchstens alle 2 s geprüft).
pub fn config() -> PathConfig {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = g.as_mut() {
        if c.checked.elapsed() < Duration::from_secs(2) {
            return c.cfg.clone();
        }
        let mtime = std::fs::metadata(config_file()).and_then(|m| m.modified()).ok();
        c.checked = Instant::now();
        if mtime == c.mtime {
            return c.cfg.clone();
        }
    }
    let file = config_file();
    let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let cfg = PathConfig::load_from(&file);
    *g = Some(Cache { checked: Instant::now(), mtime, cfg: cfg.clone() });
    cfg
}

/// Speichert die Pfad-Konfiguration und übernimmt sie sofort in diesem Prozess.
pub fn save_config(cfg: &PathConfig) -> Result<()> {
    cfg.save_to(&config_file())?;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Ok(())
}

/// Gültiger Ordner für `kind` (eingestellt oder Standard). Modelle: `FOTOFACES_MODELS` geht vor.
pub fn dir(kind: Kind) -> PathBuf {
    if kind == Kind::Models
        && let Some(p) = std::env::var_os("FOTOFACES_MODELS")
    {
        return PathBuf::from(p);
    }
    config().resolve(kind, default_dir(kind))
}

/// Ist für `kind` ein eigener Ordner eingestellt?
pub fn is_custom(kind: Kind) -> bool {
    config().get(kind).is_some_and(|p| p.is_absolute())
}

/// Ordner der Library-Datenbank (Standard `%APPDATA%\fotoSync`).
pub fn library_dir() -> PathBuf {
    dir(Kind::Library)
}

/// Library-Datenbank (Standard `%APPDATA%\fotoSync\library.sqlite`).
pub fn library_path() -> PathBuf {
    library_dir().join(LIBRARY_FILE)
}

/// Vorschau-Cache (Standard `%LOCALAPPDATA%\fotoSync\previews`, jederzeit neu erzeugbar).
pub fn preview_dir() -> PathBuf {
    dir(Kind::Previews)
}

/// Modelle (Standard `%APPDATA%\fotoSync\models`; `FOTOFACES_MODELS` lenkt um).
pub fn model_dir() -> PathBuf {
    dir(Kind::Models)
}

/// Protokolle (Standard `%APPDATA%\fotoSync\logs`).
pub fn log_dir() -> PathBuf {
    dir(Kind::Logs)
}

/// Alle Speicherorte als (Schlüssel, Bezeichnung, Ordner, eigener Ordner?) – für Anzeige und MCP.
pub fn overview() -> Vec<(&'static str, &'static str, PathBuf, bool)> {
    let cfg = config();
    Kind::ALL
        .iter()
        .map(|&k| {
            let custom = cfg.get(k).is_some_and(|p| p.is_absolute()) || (k == Kind::Models && std::env::var_os("FOTOFACES_MODELS").is_some());
            (k.key(), k.label(), dir(k), custom)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_uses_default_without_entry() {
        let app = Path::new("C:\\a\\fotoSync");
        let local = Path::new("C:\\l\\fotoSync");
        let cfg = PathConfig::default();
        assert_eq!(cfg.resolve(Kind::Library, default_dir_in(Kind::Library, app, local)), app);
        assert_eq!(cfg.resolve(Kind::Previews, default_dir_in(Kind::Previews, app, local)), local.join("previews"));
        assert_eq!(cfg.resolve(Kind::Models, default_dir_in(Kind::Models, app, local)), app.join("models"));
        assert_eq!(cfg.resolve(Kind::Logs, default_dir_in(Kind::Logs, app, local)), app.join("logs"));
    }

    #[test]
    fn resolve_ignores_relative_entries() {
        let abs = std::env::temp_dir().join("fotocore_paths_abs");
        let cfg = PathConfig { previews: Some(PathBuf::from("relativ")), models: Some(abs.clone()), ..Default::default() };
        assert_eq!(cfg.resolve(Kind::Previews, PathBuf::from("std")), PathBuf::from("std"));
        assert_eq!(cfg.resolve(Kind::Models, PathBuf::from("std")), abs);
    }

    #[test]
    fn set_default_removes_entry() {
        let def = std::env::temp_dir().join("fotocore_paths_def");
        let mut cfg = PathConfig::default();
        cfg.set(Kind::Logs, Some(std::env::temp_dir().join("x")), &def);
        assert!(cfg.logs.is_some());
        cfg.set(Kind::Logs, Some(def.clone()), &def);
        assert!(cfg.logs.is_none());
        cfg.set(Kind::Logs, Some(PathBuf::new()), &def);
        assert!(cfg.logs.is_none());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("fotocore_paths_rt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("paths.toml");
        assert_eq!(PathConfig::load_from(&file), PathConfig::default());
        let cfg = PathConfig {
            library: Some(dir.join("db")),
            pending_library_move: Some(PendingMove { to: dir.join("neu"), use_existing: false, restart_fotosync: true }),
            ..Default::default()
        };
        cfg.save_to(&file).unwrap();
        assert_eq!(PathConfig::load_from(&file), cfg);
        // kaputte Datei → Standard statt Absturz
        std::fs::write(&file, "library = 5\n[[[").unwrap();
        assert_eq!(PathConfig::load_from(&file), PathConfig::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_path_ignores_case_and_trailing_sep() {
        assert!(same_path(Path::new("/a/b/"), Path::new("/a/b")));
        if cfg!(windows) {
            assert!(same_path(Path::new("C:\\Foo\\"), Path::new("c:/foo")));
        }
    }
}
