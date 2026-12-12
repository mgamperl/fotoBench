//! Ersatzschrift für Symbole: fotoSync und fotoViewer nutzen die eingebaute egui-Schrift, der
//! Pfeile (← → ↑ ↓ ↔ ⇧ ⇄) und andere Zeichen fehlen. Die Hilfe (Tastenkürzel, Handbuch) braucht sie
//! aber. Unter Windows hängt [`add_symbol_fallback`] Segoe UI Symbol als letzte Schrift an, sonst
//! bleibt alles beim Alten.

/// Segoe UI Symbol als Ersatz hinter die vorhandenen Schriften hängen (proportional und Monospace).
pub fn add_symbol_fallback(ctx: &egui::Context) {
    let Some(dir) = std::env::var_os("WINDIR").map(std::path::PathBuf::from) else { return };
    let path = dir.join("Fonts").join("seguisym.ttf");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            log::info!("Symbolschrift {} nicht geladen: {e}", path.display());
            return;
        }
    };
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    ctx.add_font(FontInsert::new(
        "fotocore-symbol",
        egui::FontData::from_owned(bytes),
        vec![
            InsertFontFamily { family: egui::FontFamily::Proportional, priority: FontPriority::Lowest },
            InsertFontFamily { family: egui::FontFamily::Monospace, priority: FontPriority::Lowest },
        ],
    ));
}
