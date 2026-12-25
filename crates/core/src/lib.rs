//! Gemeinsame Bibliothek von fotoSync und fotoLib.
//!
//! * [`meta`] – Aufnahmedatum und Kameradaten aus JPEG/HEIF/RAF/Video
//! * [`naming`] – Platzhalter-Vorlagen für Ordner und Dateinamen
//! * [`library`] – Foto-Library (SQLite) mit Importen und Dateien
//! * [`preview`] – Vorschau-Cache (Miniatur + Bildschirmgröße)
//! * [`raw`] – Kamera-RAWs (NEF, CR2/CR3, ARW, ORF, RW2, DNG …): eingebettetes JPEG und EXIF
//! * [`album`] – Filter (Suche) und Alben, [`keywords`] – Stichwort-Index
//! * [`activity`] – Aktivitäten: Protokoll der Änderungen (Bewertung, Stichwörter, Gesichter, Alben, Verschieben) und Rückgängigmachen
//! * [`export`] – Album in einen Ordner exportieren (nur kopieren, BLAKE3-geprüft, ohne Namenskonflikte)
//! * [`filter`] – Filtergerüst: Felder (Aufnahmedaten, Qualität …) und kombinierbare Bedingungen
//! * [`exif_values`] – Aufnahmedaten als Zahlen (Blende, Zeit, ISO …) für Filter, Nachtragen im Hintergrund
//! * [`fuji_look`] – Fuji-Looks: Bildeinstellungen aus der MakerNote, benannte Profile (`looks.json`), Rezepttext lesen
//! * [`rating`] – Bewertungen (XMP-Sidecars) lesen und schreiben
//! * [`paths`] – gemeinsame Speicherorte (verlegbar über `paths.toml`), [`relocate`] – Speicherorte prüfen und umziehen
//! * [`testmode`] – Testmodus „wie beim ersten Start“ (`--fresh`): eigenes, frisches Datenverzeichnis
//! * [`intro`] (Feature `ui`) – Einführung beim ersten Start (fotoLib, fotoSync) und Platzhalter-Assistent für Namensschemata
//! * [`faces`] – Gesichter und Personen (Vorschläge, Gruppierung, Scans, Kopfdrehung)
//! * [`xmp_faces`] – Gesichtsregionen (MWG) in XMP-Sidecars
//! * [`theme`] – gemeinsame Gestaltung (Farben, Abstände, Schriftgrößen)
//! * [`ui_kit`] (Feature `ui`) – gemeinsame Bedienelemente: Schriftgrößen, verschiebbare Dialoge, Verlauf/Protokoll
//! * [`hidden`] – ausgeblendete Ordner, Alben und Personen (werden nirgends angezeigt)
//! * [`nsfw`] – NSFW-Markierung (Stichwort `nsfw`) und „NSFW ausblenden“ (unabhängig von `hidden`)
//! * [`dups`] – doppelte Fotos finden (Prüfsummen-Cache) und Behandlung vorschlagen
//! * [`semantic`] – Freitextsuche über den Bildinhalt (Suchtext → SigLIP-Textvektor, Ähnlichkeit zu den Bildvektoren; Textmodell in `fotofaces::text`)
//! * [`similar`] – Fingerabdruck des Bildinhalts (gleiches Bild, andere Datei)
//! * [`quality`] – Bildqualität aus mehreren Faktoren (Schärfe, Belichtung, Rauschen, Verwacklung) und Serien
//! * [`file_formats`] – Filter „Dateiformat“ (RAW, JPG, HEIF vorhanden oder fehlend)
//! * [`motif`] – Filter „Motiv“ aus der Gesichtererkennung (Porträt, Personen, ohne Personen, Kopfdrehung)
//! * [`quality_ai`] – KI-Bewertung (Qualität, Schärfe, Szene, Bildvektor): Tabellen, Normierung, Filterfelder; gerechnet in `fotofaces::quality`
//! * [`quality_redo`] – Bildqualität gezielt neu berechnen (Foto, Ordner, Album): Vorrang-Warteschlange für Messung und KI
//! * [`event_keywords`] – Ereignis aus dem Ordnernamen automatisch als Stichwort (Import, Umsortieren, Bestand)
//! * [`look_keywords`] – benannter Fuji-Look automatisch als Stichwort `fuji_<name>` (abschaltbar, Standard aus)
//! * [`stats`] – Statistik über die Library (Umfang, Zeitraum, Personen, Orte) und Stand von KI-Bewertung und Gesichtersuche
//! * [`integrity`] – kaputte Bild-/Videodateien finden (leer, Nullen, falscher Dateikopf)
//! * [`resort`] – bestehende Ordner nach einem Schema neu einsortieren (mit Konflikt-/Duplikatprüfung)
//! * [`sync_config`] – Konfiguration von fotoSync samt Backup-Jobs (auch in fotoLib bearbeitet)
//! * [`backup_state`] – Stand der Backups (letzter Lauf, laufendes Backup, Platten) zum Anzeigen
//! * [`library_backup`] – Sicherung der Library-DB aufs Backup-Ziel (konsistent, ohne ausgeblendete Inhalte, mit Rotation)
//! * [`video`] – Videos: Vorschaubild und Dauer über die Windows-Shell
//! * [`update`] – Programm-Aktualisierung über GitHub-Releases (Prüfen, Laden, SHA-256, Austausch)
//! * [`open_with`] – Fotos in anderen Programmen öffnen (DxO PhotoLab, greycard …): bekannte Programme, Suche, Aufruf
//! * [`help`] – eingebettete Hilfe (HTML, deutsch und englisch), [`os`] – Dateien öffnen / im Dateimanager zeigen
//! * [`fonts`] – Ersatzschrift für Pfeile und Symbole (Segoe UI Symbol)
//! * [`log_files`] – Protokolle nach einer Zahl Tage kürzen
//! * [`help_doc`] – Hilfeseiten als Blöcke zum Anzeigen im Programm, [`help_window`] – gemeinsames Hilfefenster (Tastenkürzel, Handbuch, Versionen)
//! * [`i18n`] – Sprache der Oberfläche (Deutsch/Englisch): `tr!`, `trn!`, `tk!`, Tabellen in `i18n/*.tsv`

pub mod activity;
pub mod album;
pub mod appicon;
#[cfg(test)]
mod appicon_tests;
pub mod dups;
#[cfg(feature = "ui")]
pub mod fonts;
pub mod export;
pub mod event_keywords;
pub mod look_keywords;
pub mod exif_values;
pub mod filter;
pub mod fuji_look;
pub mod semantic;
pub mod similar;
pub mod faces;
pub mod focus;
pub mod greycard;
pub mod group;
pub mod help;
pub mod help_doc;
#[cfg(feature = "ui")]
pub mod help_window;
pub mod hidden;
pub mod i18n;
pub mod log_files;
pub mod open_with;
pub mod integrity;
pub mod keywords;
pub mod library;
pub mod library_backup;
pub mod meta;
pub mod file_formats;
pub mod motif;
pub mod naming;
pub mod nsfw;
pub mod os;
pub mod paths;
pub mod preview;
pub mod quality;
pub mod quality_ai;
pub mod quality_redo;
pub mod raw;
pub mod relocate;
pub mod rating;
pub mod resort;
pub mod stats;
pub mod sync_config;
pub mod testmode;
pub mod backup_state;
pub mod theme;
#[cfg(feature = "ui")]
pub mod ui_kit;
#[cfg(feature = "ui")]
pub mod intro;
pub mod update;
pub mod video;
pub mod xmp;
pub mod xmp_faces;

/// Dateigröße für die Anzeige: „812 KB“ unter 1 MB, sonst „24,3 MB“, „1,2 GB“ bzw. „1,1 TB“
/// (im Englischen mit Dezimalpunkt).
pub fn size_text(bytes: u64) -> String {
    size_text_in(bytes, i18n::lang())
}

fn size_text_in(bytes: u64, lang: i18n::Lang) -> String {
    const MB: f64 = 1_048_576.0;
    let b = bytes as f64;
    let (v, unit) = if b >= 1024.0 * 1024.0 * MB {
        (b / (1024.0 * 1024.0 * MB), "TB")
    } else if b >= 1024.0 * MB {
        (b / (1024.0 * MB), "GB")
    } else if b >= MB {
        (b / MB, "MB")
    } else {
        return format!("{} KB", bytes.div_ceil(1024));
    };
    format!("{v:.1} {unit}").replace('.', &i18n::decimal_sep(lang).to_string())
}

/// Anzahl mit Tausendertrenner: „52.310“ (englisch „52,310“).
pub fn count_text(n: u64) -> String {
    count_text_in(n, i18n::lang())
}

fn count_text_in(n: u64, lang: i18n::Lang) -> String {
    let sep = i18n::thousands_sep(lang);
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod size_tests {
    #[test]
    fn count_text_groups() {
        assert_eq!(super::count_text(0), "0");
        assert_eq!(super::count_text(999), "999");
        assert_eq!(super::count_text(1000), "1.000");
        assert_eq!(super::count_text(52_310), "52.310");
        assert_eq!(super::count_text(1_234_567), "1.234.567");
        assert_eq!(super::count_text_in(1_234_567, crate::i18n::Lang::En), "1,234,567");
    }

    #[test]
    fn size_text_units() {
        assert_eq!(super::size_text(500), "1 KB");
        assert_eq!(super::size_text(812 * 1024), "812 KB");
        assert_eq!(super::size_text(1_048_575), "1024 KB");
        assert_eq!(super::size_text(25_480_000), "24,3 MB");
        assert_eq!(super::size_text(3 << 30), "3,0 GB");
        assert_eq!(super::size_text(1_246_633_372_811), "1,1 TB");
        assert_eq!(super::size_text_in(25_480_000, crate::i18n::Lang::En), "24.3 MB");
    }
}
