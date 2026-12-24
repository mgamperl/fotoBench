//! Konfiguration von fotoSync (`%APPDATA%\fotoSync\config.toml`).
//!
//! Liegt in fotocore, weil auch fotoLib die Backup-Jobs anzeigt und bearbeitet. Änderungen
//! immer mit [`Config::update`] (lesen – ändern – atomar schreiben), damit keine Felder
//! verloren gehen, die gerade ein anderes Programm geschrieben hat. Der fotoSync-Dienst liest
//! die Datei bei jeder Backup-Prüfung (spätestens jede Minute) neu ein.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "fotoSync";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeletePolicy {
    /// Nach erfolgreichem Sync nachfragen.
    #[default]
    Ask,
    /// Verifizierte Dateien immer löschen.
    Always,
    /// Niemals löschen.
    Never,
}

impl DeletePolicy {
    pub const ALL: [DeletePolicy; 3] = [DeletePolicy::Ask, DeletePolicy::Always, DeletePolicy::Never];
    /// Bezeichnung in der Oberflächensprache.
    pub fn label(self) -> &'static str {
        match self {
            DeletePolicy::Ask => crate::tr!("Nachfragen"),
            DeletePolicy::Always => crate::tr!("Immer löschen"),
            DeletePolicy::Never => crate::tr!("Nie löschen"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CardMode {
    /// Karte wird automatisch synchronisiert.
    #[default]
    Sync,
    /// Karte wird ignoriert.
    Ignore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Card {
    /// ID aus der Datei `.fotosync-id` im Hauptverzeichnis der Karte.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: CardMode,
    #[serde(default)]
    pub delete_policy: DeletePolicy,
    /// Karte nach einem Sync ohne Fehler automatisch auswerfen (im Popup einmalig abwählbar).
    #[serde(default)]
    pub auto_eject: bool,
    /// Seriennummern der Kameras, deren Bilder auf der Karte waren. Dient zum
    /// Wiedererkennen der Karte nach dem Formatieren in der Kamera.
    #[serde(default)]
    pub camera_serials: Vec<String>,
}

/// Ein Backup: Quellordner -> Ordner auf einer Backup-Platte.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupPair {
    pub id: String,
    pub name: String,
    /// Zu sichernder Ordner, z. B. `D:\Fotos\Fuji XT5\Catalog`.
    pub source: String,
    /// ID aus `.fotosync-backup-id` im Hauptverzeichnis der Backup-Platte.
    pub drive_id: String,
    /// Bezeichnung der Platte (nur zur Anzeige).
    pub drive_label: String,
    /// Zielordner relativ zum Hauptverzeichnis der Platte, z. B. `FotoBackup\Catalog`.
    pub target_folder: String,
    pub enabled: bool,
    /// Tage, die im Katalog gelöschte Dateien in `_entfernt` bleiben.
    pub grace_days: u32,
    /// In diesem Zeitraum wird jede gesicherte Datei einmal nachgeprüft.
    pub scrub_days: u32,
    /// Abstand der automatischen Läufe, solange die Platte angeschlossen ist.
    pub interval_hours: u32,
    /// Fehlen mehr als so viele Prozent der Dateien, wird nichts entfernt.
    pub max_removal_percent: u32,
    /// Noch nicht verknüpfte Platte: Laufwerksbuchstabe (z. B. `W:`), unter dem sie beim
    /// nächsten Anstecken erwartet wird. Dann wird sie markiert und verknüpft.
    pub bind_drive_letter: String,
    /// Weitere Ordner außerhalb von `source` (absolute Pfade, samt Unterordnern). Sie landen
    /// im Ziel unter `_Weitere Ordner\<Pfad ohne Doppelpunkt>`, siehe [`extra_prefix`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// Library-Datenbank bei jedem Lauf mitsichern (ohne ausgeblendete Inhalte), siehe
    /// `library_backup`. Ablage: `<Ziel>\_fotoSync\library-….sqlite`.
    pub library_db: bool,
    /// So viele Stände der Library-Datenbank bleiben im Ziel (ältere werden gelöscht).
    pub library_db_keep: u32,
}

/// Ordner im Backup-Ziel für die weiteren Ordner eines Jobs ([`BackupPair::folders`]).
pub const EXTRA_DIR: &str = "_Weitere Ordner";

/// Pfad im Ziel (relativ zum Zielordner) für einen weiteren Ordner:
/// `D:\Fotos\Scans` → `_Weitere Ordner\D\Fotos\Scans`, `\\nas\fotos\x` → `_Weitere Ordner\nas\fotos\x`.
pub fn extra_prefix(folder: &Path) -> String {
    let mut parts = vec![EXTRA_DIR.to_string()];
    for c in folder.components() {
        match c {
            std::path::Component::Prefix(p) => {
                for s in p.as_os_str().to_string_lossy().split(['\\', '/']) {
                    let s = s.trim_end_matches(':');
                    if !s.is_empty() && s != "?" && s != "." {
                        parts.push(s.to_string());
                    }
                }
            }
            std::path::Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
            _ => {}
        }
    }
    parts.join(std::path::MAIN_SEPARATOR_STR)
}

/// Pfad ohne abschließenden Trenner, mit einheitlichen Trennern.
pub fn clean_folder(p: &str) -> String {
    let mut s = crate::os::native_seps(p.trim());
    while s.len() > 1 && s.ends_with(crate::os::SEP) && !s.ends_with(":\\") {
        s.pop();
    }
    s
}

/// Liegt `path` in `folder` (oder ist es)? Groß-/Kleinschreibung egal.
pub fn within(path: &Path, folder: &Path) -> bool {
    let p = clean_folder(&path.to_string_lossy()).trim_end_matches(crate::os::SEP).to_lowercase();
    let f = clean_folder(&folder.to_string_lossy()).trim_end_matches(crate::os::SEP).to_lowercase();
    !f.is_empty() && (p == f || (p.len() > f.len() && p.starts_with(&f) && p[f.len()..].starts_with(crate::os::SEP)))
}

/// Warum ein Ordner schon zu einem Backup gehört.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Covered {
    /// Ist die Quelle oder liegt darin.
    Source,
    /// Ist ein weiterer Ordner des Jobs oder liegt darin (Text: dieser Ordner).
    Folder(String),
}

impl BackupPair {
    /// Alle zu sichernden Ordner: (Pfad im Ziel, Ordner). Die Quelle steht vorn mit leerem Pfad;
    /// weitere Ordner, die schon in der Quelle oder einem anderen Ordner liegen, fallen weg.
    pub fn roots(&self) -> Vec<(String, PathBuf)> {
        let mut out: Vec<(String, PathBuf)> = Vec::new();
        if !self.source.trim().is_empty() {
            out.push((String::new(), PathBuf::from(clean_folder(&self.source))));
        }
        let mut extras: Vec<PathBuf> =
            self.folders.iter().map(|f| clean_folder(f)).filter(|f| !f.is_empty()).map(PathBuf::from).collect();
        // Kürzere zuerst, damit enthaltene Unterordner wegfallen
        extras.sort_by_key(|p| p.as_os_str().len());
        for f in extras {
            if out.iter().any(|(_, r)| within(&f, r)) {
                continue;
            }
            out.push((extra_prefix(&f), f));
        }
        out
    }

    /// Wird `folder` von diesem Job schon gesichert?
    pub fn covers(&self, folder: &Path) -> Option<Covered> {
        if !self.source.trim().is_empty() && within(folder, Path::new(&clean_folder(&self.source))) {
            return Some(Covered::Source);
        }
        self.folders.iter().find(|f| within(folder, Path::new(&clean_folder(f)))).map(|f| Covered::Folder(clean_folder(f)))
    }

    /// Nimmt einen weiteren Ordner auf. Ordner, die darin liegen, werden dabei überflüssig und
    /// entfallen. Fehlertext, wenn er schon gesichert wird.
    pub fn add_folder(&mut self, folder: &Path) -> Result<(), String> {
        let f = clean_folder(&folder.to_string_lossy());
        if f.is_empty() {
            return Err(crate::tr!("Kein Ordner angegeben").into());
        }
        match self.covers(Path::new(&f)) {
            Some(Covered::Source) => return Err(crate::tr!("„{f}“ liegt schon in der Quelle von „{job}“", f, job = self.name)),
            Some(Covered::Folder(o)) => return Err(crate::tr!("„{f}“ wird von „{job}“ schon gesichert (über {o})", f, job = self.name, o)),
            None => {}
        }
        self.folders.retain(|o| !within(Path::new(&clean_folder(o)), Path::new(&f)));
        self.folders.push(f);
        Ok(())
    }

    /// Entfernt einen weiteren Ordner (true = war vorhanden).
    pub fn remove_folder(&mut self, folder: &str) -> bool {
        let f = clean_folder(folder).to_lowercase();
        let n = self.folders.len();
        self.folders.retain(|o| clean_folder(o).to_lowercase() != f);
        self.folders.len() != n
    }
}

/// Neue, eindeutige ID für einen Backup-Job.
pub fn new_pair_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    blake3::hash(format!("{t}-{}", std::process::id()).as_bytes()).to_hex()[..12].to_string()
}

impl Default for BackupPair {
    fn default() -> Self {
        BackupPair {
            id: String::new(),
            name: "Backup".into(),
            source: String::new(),
            drive_id: String::new(),
            drive_label: String::new(),
            target_folder: "FotoBackup".into(),
            enabled: true,
            grace_days: 30,
            scrub_days: 90,
            interval_hours: 6,
            max_removal_percent: 5,
            bind_drive_letter: String::new(),
            folders: Vec::new(),
            library_db: true,
            library_db_keep: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Zielordner für Fotos (mit Platzhaltern).
    pub photo_folder: String,
    /// Zielordner für Videos (mit Platzhaltern).
    pub video_folder: String,
    /// Dateiname ohne Endung (mit Platzhaltern). Die Originalendung wird angehängt.
    pub file_name: String,
    /// Reguläre Ausdrücke, die aus dem Originalnamen entfernt werden (`{name}`).
    pub remove_patterns: Vec<String>,
    pub photo_extensions: Vec<String>,
    pub video_extensions: Vec<String>,
    /// Stand der RAW-Endungen in `photo_extensions`: 0 = alte Liste, 1 = alle Endungen aus
    /// [`crate::group::RAW_EXT`] wurden einmal ergänzt (NRW, PEF, SRW, 3FR …). Einmalig, damit
    /// bewusst entfernte Endungen entfernt bleiben.
    #[serde(default)]
    pub raw_formats: u32,
    /// Sekunden, bis der Sync ohne Ereignisnamen startet.
    pub event_timeout_secs: u32,
    pub autostart: bool,
    /// Zuletzt verwendete Ereignisse (neueste zuerst).
    pub event_history: Vec<String>,
    pub cards: Vec<Card>,
    /// Zusammenfassung des letzten Syncs (wird vom Hintergrunddienst geschrieben).
    pub last_sync: String,
    /// Backups des Katalogs auf externe Platten.
    pub backups: Vec<BackupPair>,
    /// Wurde die Backup-Einrichtung schon einmal angeboten?
    pub backup_setup_offered: bool,
    /// Täglich nach einer neuen Programmversion suchen (`fotocore::update`).
    pub update_check: bool,
    /// Gefundene Updates ohne Rückfrage installieren (sobald kein Sync/Backup läuft).
    pub update_auto: bool,
    /// GitHub-Repository für Updates (`besitzer/name`); leer = das beim Bauen eingetragene.
    pub update_repo: String,
    /// So viele SD-Karten-Syncs bleiben im Verlauf (ältere werden gelöscht).
    pub history_keep_syncs: u32,
    /// So viele Läufe je Backup bleiben im Verlauf.
    pub history_keep_backups: u32,
    /// Protokollzeilen älter als so viele Tage löschen (0 = nie), `crate::log_files`.
    pub log_keep_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            photo_folder: r"D:\Fotos\Fuji XT5\Catalog\{date:yyyy}\{date:mm}\{date:yyyymmdd}[_{event}]".into(),
            video_folder: r"D:\Fotos\Fuji XT5\Videos\{date:yyyy}\{date:mm}\{date:yyyymmdd}[_{event}]".into(),
            file_name: "{date:yyyymmdd}_{date:hhnnss}_{name}".into(),
            remove_patterns: crate::naming::default_remove_patterns(),
            photo_extensions: ["jpg", "jpeg", "hif", "heif", "heic", "tif", "tiff", "png"]
                .iter()
                .chain(crate::group::RAW_EXT)
                .map(|s| s.to_string())
                .collect(),
            raw_formats: RAW_FORMATS,
            video_extensions: ["mov", "mp4", "m4v", "avi", "mts", "m2ts"].iter().map(|s| s.to_string()).collect(),
            event_timeout_secs: 30,
            autostart: true,
            event_history: Vec::new(),
            cards: Vec::new(),
            last_sync: String::new(),
            backups: Vec::new(),
            backup_setup_offered: false,
            update_check: true,
            update_auto: false,
            update_repo: String::new(),
            history_keep_syncs: 500,
            history_keep_backups: 500,
            log_keep_days: 30,
        }
    }
}

pub fn app_dir() -> PathBuf {
    crate::paths::app_dir()
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.toml")
}

/// Protokolle (verlegbar, siehe [`crate::paths::log_dir`]).
pub fn log_dir() -> PathBuf {
    crate::paths::log_dir()
}

/// Aktueller Stand von [`Config::raw_formats`].
const RAW_FORMATS: u32 = 1;

pub enum FileKind {
    Photo,
    Video,
}

impl Config {
    pub fn load() -> Result<Config> {
        let path = config_path();
        if !path.exists() {
            let cfg = Config::default();
            cfg.save()?;
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("{} lesen", path.display()))?;
        let mut cfg: Config = toml::from_str(&text).with_context(|| format!("{} ist ungültig", path.display()))?;
        cfg.add_raw_formats();
        Ok(cfg)
    }

    /// Ergänzt einmalig alle bekannten RAW-Endungen (ältere Konfigurationen kannten nur einige),
    /// damit z. B. NRW, PEF oder SRW von der Karte kopiert werden.
    fn add_raw_formats(&mut self) {
        if self.raw_formats >= RAW_FORMATS {
            return;
        }
        for ext in crate::group::RAW_EXT {
            if !self.photo_extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                self.photo_extensions.push(ext.to_string());
            }
        }
        self.raw_formats = RAW_FORMATS;
    }

    /// Schreibt die Konfiguration atomar (temporäre Datei + Umbenennen).
    pub fn save(&self) -> Result<()> {
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Lädt die aktuelle Konfiguration, wendet `f` an und speichert sie.
    pub fn update<F: FnOnce(&mut Config)>(f: F) -> Result<Config> {
        let mut cfg = Config::load()?;
        f(&mut cfg);
        cfg.save()?;
        Ok(cfg)
    }

    pub fn kind_of(&self, ext: &str) -> Option<FileKind> {
        let ext = ext.to_ascii_lowercase();
        if self.photo_extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext)) {
            Some(FileKind::Photo)
        } else if self.video_extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext)) {
            Some(FileKind::Video)
        } else {
            None
        }
    }

    pub fn card(&self, id: &str) -> Option<&Card> {
        self.cards.iter().find(|c| c.id == id)
    }

    pub fn card_mut(&mut self, id: &str) -> Option<&mut Card> {
        self.cards.iter_mut().find(|c| c.id == id)
    }

    pub fn remember_event(&mut self, event: &str) {
        let event = event.trim();
        if event.is_empty() {
            return;
        }
        self.event_history.retain(|e| !e.eq_ignore_ascii_case(event));
        self.event_history.insert(0, event.to_string());
        self.event_history.truncate(100);
    }

    /// Streicht `event` aus den Vorschlägen (Groß-/Kleinschreibung egal). Ordner und Fotos
    /// mit diesem Ereignis bleiben unverändert.
    pub fn forget_event(&mut self, event: &str) {
        let event = event.trim();
        self.event_history.retain(|e| !e.trim().eq_ignore_ascii_case(event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_formats_added_once() {
        let mut c: Config = toml::from_str("photo_extensions = [\"raf\", \"jpg\", \"nef\"]").unwrap();
        assert_eq!(c.raw_formats, 0);
        c.add_raw_formats();
        assert!(["nrw", "pef", "srw", "3fr", "cr3", "orf", "rw2"].iter().all(|e| c.photo_extensions.iter().any(|x| x == e)));
        assert_eq!(c.photo_extensions.iter().filter(|e| *e == "nef").count(), 1);
        assert!(c.kind_of("NEF").is_some());
        // bewusst entfernt: bleibt entfernt
        c.photo_extensions.retain(|e| e != "pef");
        let mut again: Config = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        again.add_raw_formats();
        assert!(!again.photo_extensions.iter().any(|e| e == "pef"));
        // neue Konfiguration: alles schon drin
        let d = Config::default();
        assert_eq!(d.raw_formats, RAW_FORMATS);
        assert!(matches!(d.kind_of("nef"), Some(FileKind::Photo)) && matches!(d.kind_of("NRW"), Some(FileKind::Photo)));
    }

    fn pair(source: &str) -> BackupPair {
        BackupPair { id: "p".into(), name: "Katalog".into(), source: source.into(), ..Default::default() }
    }

    #[cfg(windows)]
    #[test]
    fn extra_prefix_paths() {
        assert_eq!(extra_prefix(Path::new(r"D:\Fotos\Scans")), r"_Weitere Ordner\D\Fotos\Scans");
        assert_eq!(extra_prefix(Path::new(r"\nas\fotos\Alt")), r"_Weitere Ordner\nas\fotos\Alt");
    }

    #[cfg(windows)]
    #[test]
    fn covers_and_add_folder() {
        let mut p = pair(r"D:\Fotos\Catalog\");
        assert_eq!(p.covers(Path::new(r"d:\fotos\catalog\2024\05")), Some(Covered::Source));
        assert_eq!(p.covers(Path::new(r"D:\Fotos\Catalog2")), None);
        assert!(p.add_folder(Path::new(r"D:\Fotos\Catalog\2024")).is_err());
        p.add_folder(Path::new(r"E:\Scans\1990\")).unwrap();
        assert_eq!(p.folders, vec![r"E:\Scans\1990".to_string()]);
        assert_eq!(p.covers(Path::new(r"E:\Scans\1990\Urlaub")), Some(Covered::Folder(r"E:\Scans\1990".into())));
        // Oberordner ersetzt den enthaltenen Ordner
        p.add_folder(Path::new(r"E:\Scans")).unwrap();
        assert_eq!(p.folders, vec![r"E:\Scans".to_string()]);
        let roots = p.roots();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0], (String::new(), PathBuf::from(r"D:\Fotos\Catalog")));
        assert_eq!(roots[1], (r"_Weitere Ordner\E\Scans".to_string(), PathBuf::from(r"E:\Scans")));
        assert!(p.remove_folder(r"e:\scans\"));
        assert!(p.folders.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn roots_skip_nested_extras() {
        let mut p = pair(r"D:\Fotos");
        p.folders = vec![r"D:\Fotos\X".into(), r"E:\A\B".into(), r"E:\A".into()];
        let r: Vec<String> = p.roots().into_iter().map(|(_, f)| f.display().to_string()).collect();
        assert_eq!(r, vec![r"D:\Fotos".to_string(), r"E:\A".to_string()]);
    }

    #[test]
    fn old_config_without_folders_still_loads() {
        let text = "backups = [{ id = \"a\", name = \"B\", source = \"x\" }]\n";
        let c: Config = toml::from_str(text).unwrap();
        assert!(c.backups[0].folders.is_empty());
        assert_eq!(c.backups[0].interval_hours, 6);
    }

    #[test]
    fn event_history_remember_and_forget() {
        let mut c = Config::default();
        for e in ["Hochzeit", "Urlaub", " hochzeit ", ""] {
            c.remember_event(e);
        }
        assert_eq!(c.event_history, ["hochzeit", "Urlaub"]);
        c.forget_event("HOCHZEIT ");
        c.forget_event("gibt es nicht");
        assert_eq!(c.event_history, ["Urlaub"]);
    }
}
