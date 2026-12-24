//! Einstellungen von fotoLib (`%APPDATA%\fotoSync\fotorating.toml`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Bewertung zusätzlich in Kamera-JPGs einbetten (für Lightroom/DxO bei einzeln behandelten JPGs).
    pub embed_jpeg: bool,
    /// Für RAWs mit JPG/HIF daneben zusätzlich `<stem>.RAF.xmp` anlegen, damit Greycard die
    /// Bewertung sieht (liest `fotocore::rating::greycard_setting`).
    pub greycard_xmp: bool,
    /// Ereignis aus dem Ordnernamen automatisch als Stichwort (liest
    /// `fotocore::event_keywords::enabled`, auch in fotoSync).
    pub event_keywords: bool,
    /// Benannten Fuji-Look als Stichwort `fuji_<name>` schreiben (liest
    /// `fotocore::look_keywords::enabled`, auch in fotoSync). Einschalten nur nach Rückfrage.
    pub look_keywords: bool,
    /// KI-Bewertung (Qualität, Schärfe) im Hintergrund berechnen (`fotofaces::quality`).
    pub ai_quality: bool,
    /// Nach Pick/Reject/„zu löschen“ automatisch zum nächsten Bild.
    pub auto_advance: bool,
    /// Auto-Weiter auch nach Sterne-Bewertungen.
    pub advance_on_stars: bool,
    /// Fokuspunkt einblenden.
    pub show_focus: bool,
    /// Erkannte Gesichter mit Namen im Einzelbild einblenden.
    pub show_faces: bool,
    /// Info-Spalte mit Aufnahmedaten (Brennweite, Belichtung …) rechts anzeigen.
    pub show_info: bool,
    /// Reihenfolge der Abschnitte in der Info-Spalte (Schlüssel aus `ui::info::Section`; leer =
    /// Standard). Als Text, damit ein unbekannter Eintrag nicht alle Einstellungen verwirft.
    pub info_order: Vec<String>,
    /// Zugeklappte Abschnitte der Info-Spalte (gleiche Schlüssel)
    pub info_collapsed: Vec<String>,
    /// Abgewählte Abschnitte („look“) und Angaben („shot.gps“) der Info-Spalte
    pub info_hidden: Vec<String>,
    /// Filmstreifen (vorige/nächste Bilder) unter Einzelbild und Vergleich.
    pub show_filmstrip: bool,
    /// Galerie: Fotos mit Gesichtern ohne Namen markieren.
    pub show_unnamed: bool,
    /// Programme für Rechtsklick → „Öffnen in“ (Reihenfolge wie im Menü).
    pub open_tools: Vec<fotocore::open_with::Tool>,
    /// Zoomstufe für Leertaste/Klick (1.0 = 100 %).
    pub zoom: f32,
    /// Kantenlänge der Miniaturen in der Galerie.
    pub thumb_size: f32,
    pub show_sources: bool,
    pub last_import: Option<i64>,
    pub last_folder: Option<String>,
    /// Zuletzt gewählte Person im Tab „Personen“
    pub last_person: Option<i64>,
    /// Schwelle für „Sichere übernehmen“ bei den Gesichter-Vorschlägen (0..1)
    pub sure_threshold: f32,
    /// Reihenfolge der Fotos einer Person im Tab „Personen“
    pub person_order: fotocore::faces::PersonOrder,
    /// Aufgeklappte Ordner im Ordnerbaum (Pfade in Kleinbuchstaben).
    pub expanded_folders: Vec<String>,
    /// Ordnerbaum schon einmal eingerichtet (sonst werden Wurzel und neuestes Jahr aufgeklappt).
    pub folder_tree_init: bool,
    /// Favoriten-Ordner (Pfade wie in der Library).
    pub favorite_folders: Vec<String>,
    /// In fotoLib angelegte, noch leere Ordner: erscheinen im Ordnerbaum, bis Fotos darin
    /// liegen (die Library kennt nur Ordner mit Fotos).
    pub created_folders: Vec<String>,
    /// Zugeklappte Abschnitte der Seitenleiste („favoriten“, „ordner“, „importe“, „library“).
    pub collapsed_sections: Vec<String>,
    /// Videos: Lautstärke (0–100), stumm, am Ende von vorn (wie im fotoViewer)
    pub video_volume: u32,
    pub video_muted: bool,
    pub video_repeat: bool,
    /// Vorlagen für „Umsortieren“ (leer = beim ersten Öffnen aus den fotoSync-Einstellungen)
    pub resort_presets: Vec<fotocore::resort::Preset>,
    /// Zuletzt verwendete Vorlage (Index in `resort_presets`)
    pub resort_last: usize,
    /// Als NSFW markierte Fotos (Stichwort `nsfw`) überall ausblenden (Menü Ansicht; liest
    /// auch `fotocore::nsfw::hidden` in anderen Programmen)
    pub hide_nsfw: bool,
    /// Im Einzelbild beim Blättern Fotos überspringen, die beim Öffnen des Einzelbilds schon
    /// abgelehnt waren (in dieser Runde abgelehnte bleiben erreichbar)
    pub skip_rejected: bool,
    /// Zuletzt im Filter gewählte Stichwörter, neueste zuerst (Vorschläge im Menü „+ Stichwort“)
    pub recent_keywords: Vec<String>,
    /// Aus den Stichwort-Vorschlägen genommene Stichwörter (× am Vorschlag); die Fotos
    /// behalten sie, nur Autovervollständigung und „+ Stichwort“ zeigen sie nicht mehr
    pub hidden_keyword_suggestions: Vec<String>,
    /// Hintergrund hinter dem Bild in Einzelbild und Vergleich (Rechtsklick neben das Bild)
    pub image_bg: ImageBg,
    /// Bedienelemente zum Setzen der NSFW-Markierung zeigen (Kontextmenü, Bewertungsleiste,
    /// Info-Spalte; Menü Ansicht). Getrennt von `hide_nsfw`, das die Fotos selbst ausblendet.
    pub nsfw_controls: bool,
    /// Trennzeilen mit Datum in der Galerie (Menü Ansicht)
    pub dividers: Dividers,
    /// Reihenfolge von „Alle Fotos“, Suche, Alben und übergeordneten Ordnern (Menü Ansicht);
    /// Ordner der untersten Ebene bleiben chronologisch
    pub library_order: LibraryOrder,
    /// Ordneransicht mit Unterordnern: Fotos nach Unterordner gliedern (je Unterordner eine
    /// Trennzeile) statt über alle Unterordner nach Datum
    pub by_subfolder: bool,
    /// Zuletzt gewählter Zielordner und Optionen für „Album exportieren“
    pub export_dir: String,
    pub export: fotocore::export::Options,
}

/// Trennzeilen in der Galerie nach Aufnahmedatum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dividers {
    #[default]
    None,
    Day,
    Month,
    /// Je Unterordner (nur intern: Ordneransicht mit „nach Unterordnern gliedern“)
    Folder,
}

/// Reihenfolge der Library-Ansichten nach Aufnahmezeit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryOrder {
    #[default]
    Newest,
    Oldest,
}

/// Wählbarer Bildhintergrund (Farben aus `fotocore::theme::color`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageBg {
    #[default]
    Dark,
    Grey,
    White,
}

impl ImageBg {
    pub const ALL: [ImageBg; 3] = [ImageBg::Dark, ImageBg::Grey, ImageBg::White];

    pub fn name_de(self) -> &'static str {
        match self {
            ImageBg::Dark => fotocore::tr!("Dunkel"),
            ImageBg::Grey => fotocore::tr!("Grau"),
            ImageBg::White => fotocore::tr!("Weiß"),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            embed_jpeg: false,
            greycard_xmp: true,
            event_keywords: true,
            look_keywords: false,
            ai_quality: true,
            auto_advance: false,
            advance_on_stars: false,
            show_focus: true,
            show_faces: true,
            show_info: false,
            info_order: Vec::new(),
            info_collapsed: Vec::new(),
            info_hidden: Vec::new(),
            show_filmstrip: true,
            show_unnamed: false,
            open_tools: Vec::new(),
            zoom: 1.0,
            thumb_size: 190.0,
            show_sources: true,
            last_import: None,
            last_folder: None,
            last_person: None,
            sure_threshold: crate::faces::SURE_DEFAULT,
            person_order: Default::default(),
            expanded_folders: Vec::new(),
            folder_tree_init: false,
            favorite_folders: Vec::new(),
            created_folders: Vec::new(),
            collapsed_sections: Vec::new(),
            video_volume: 80,
            video_muted: false,
            video_repeat: false,
            resort_presets: Vec::new(),
            resort_last: 0,
            hide_nsfw: false,
            skip_rejected: false,
            recent_keywords: Vec::new(),
            hidden_keyword_suggestions: Vec::new(),
            image_bg: ImageBg::Dark,
            nsfw_controls: true,
            dividers: Dividers::None,
            library_order: LibraryOrder::Newest,
            by_subfolder: false,
            export_dir: String::new(),
            export: fotocore::export::Options::default(),
        }
    }
}

fn path() -> std::path::PathBuf {
    fotocore::paths::app_dir().join("fotorating.toml")
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read_to_string(path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        match toml::to_string_pretty(self) {
            Ok(s) => {
                if let Err(e) = std::fs::create_dir_all(fotocore::paths::app_dir()).and_then(|_| std::fs::write(path(), s)) {
                    log::warn!("Einstellungen speichern: {e}");
                }
            }
            Err(e) => log::warn!("Einstellungen: {e}"),
        }
    }
}
