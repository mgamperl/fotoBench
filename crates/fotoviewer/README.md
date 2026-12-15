# fotoViewer

Schneller Bildbetrachter als Ersatz für die Windows-Fotos-App. Er arbeitet ordnerbasiert und fasst RAF, JPG und HIF mit gleichem Dateinamen zu **einem** Eintrag zusammen.

## Start

```
fotoviewer.exe <bilddatei>
```

Das Fenster zeigt die Datei sofort an. Den Ordner liest fotoViewer im Hintergrund ein. Gibt es im fotoSync-Vorschau-Cache schon eine Vorschau, erscheint diese zuerst. Bei großen JPGs zeigt fotoViewer zuerst kurz das eingebettete Vorschaubild, bis das volle Bild dekodiert ist.

## Formate

| Format | Dekodierung |
|---|---|
| JPG, PNG, GIF, WebP, BMP, TIFF, ICO | eingebaut (`image`) |
| RAF | eingebettetes JPEG (4416 × 2944, schnell) |
| HEIF/HEIC/HIF, AVIF | Windows Imaging Component, benötigt „HEIF-Bilderweiterungen“ aus dem Store |
| andere RAWs (DNG, CR3, NEF, ARW …) | Windows Imaging Component, benötigt „Raw-Bilderweiterung“ aus dem Store |

Die EXIF-Orientierung wird immer berücksichtigt.

## Tasten

| Taste | Einzelbild | Galerie |
|---|---|---|
| → ↓ Bild↓ Leertaste, Strg+Mausrad runter | nächstes Bild | Auswahl bewegen |
| ← ↑ Bild↑ Rücktaste, Strg+Mausrad hoch | vorheriges Bild | Auswahl bewegen |
| Pos1 / Ende | erstes / letztes Bild | erstes / letztes Bild |
| Tab (Umschalt+Tab), R | JPG ↔ RAF ↔ HIF umschalten | – |
| Esc | Vollbild verlassen, sonst Galerie | Programm schließen |
| Enter, G | Galerie | Bild öffnen (auch Doppelklick) |
| F11, F | Vollbild | Vollbild (F11) |
| Mausrad, + / − | Zoom | – |
| Strg+Mausrad | nächstes / vorheriges Bild | Miniaturgröße |
| 0 / 1, Doppelklick | Einpassen / 100 % | – |
| Ziehen | Ausschnitt verschieben | – |
| C | Zuschneiden | – |
| Strg+R | Größe ändern | – |
| Strg+S | Speichern-Dialog | – |
| Entf | ganze Gruppe in den Papierkorb | ganze Gruppe in den Papierkorb |
| Umschalt+Entf | nur die angezeigte Datei in den Papierkorb | – |
| Strg+P | Drucken (Windows-Druckassistent) | – |
| I | Infozeile ein/aus | – |
| Strg+O | Datei öffnen | Datei öffnen |

Dateien lassen sich auch ins Fenster ziehen.

## Zuschneiden und Größe ändern

- **Zuschneiden (C):** Im Bild einen Rahmen aufziehen, dann an Ecken und Kanten anpassen oder verschieben. Seitenverhältnisse: Frei, Original, 3:2, 4:3, 16:9, 1:1. Mit „Hoch/Quer“ oder X drehst du das Verhältnis. Enter übernimmt, Esc bricht ab.
- **Größe (Strg+R):** Breite und Höhe frei eingeben, als Prozent (25/50/75 %) oder über die lange Kante (1920/2560/3840 px).
- Danach erscheint die Leiste „Bearbeitet“ mit den Knöpfen **Speichern**, **Als Kopie speichern** und **Verwerfen**:
  - **Speichern** überschreibt das Original. Das geht nur bei JPG, PNG, TIFF, BMP und WebP.
  - **Als Kopie speichern** legt `<name>_bearbeitet.<ext>` an. RAF- und HEIF-Quellen werden als JPG gespeichert.
- Strg+S öffnet einen Dialog mit beiden Möglichkeiten. Navigierst du mit ungespeicherten Änderungen weg, fragt fotoViewer nach.
- JPGs werden mit Qualität 92 gespeichert. EXIF und ICC-Profil des Originals bleiben erhalten. Die Orientierung wird auf „normal“ gesetzt und die Pixelmaße werden angepasst.

## Löschen

Löschen verschiebt die Dateien ohne Rückfrage in den Papierkorb.

- **Entf** löscht die ganze Gruppe, also RAF, JPG und HIF, samt Sidecars (`<stem>.xmp`, `<datei>.xmp`, `<datei>.dop`, `.pp3`).
- **Umschalt+Entf** löscht nur die angezeigte Datei und ihre dateibezogenen Sidecars. `<stem>.xmp` bleibt erhalten, solange noch eine Datei der Gruppe existiert.

Die fotoSync-Library wird dabei nicht verändert.

## Als Standard-Bildbetrachter einrichten

1. Die `fotoviewer.exe` an ihren festen Platz kopieren, z. B. `C:\Program Files\fotoSync\` oder `%LOCALAPPDATA%\fotoSync\`. Die Registrierung merkt sich den aktuellen Pfad.
2. Einmal ausführen:
   ```
   fotoviewer.exe --register
   ```
   Das trägt fotoViewer unter `HKCU` ein: ProgID `fotoViewer.Bild`, Capabilities, `RegisteredApplications` und „Öffnen mit“. Danach öffnet sich **Einstellungen → Apps → Standard-Apps → fotoViewer**.
3. Dort oben auf **„Standard festlegen“** klicken. Fehlt der Knopf, jede gewünschte Endung (`.jpg`, `.png`, `.heic`, `.hif`, `.raf` …) einzeln anklicken und **fotoViewer** wählen.
   Alternativ im Explorer: Rechtsklick auf ein Bild → *Öffnen mit* → *Andere App auswählen* → **fotoViewer** → **Immer**.

Windows 11 erlaubt Programmen nicht, sich selbst als Standard einzutragen. Diesen Schritt musst du in den Einstellungen selbst klicken.

Rückgängig machen: `fotoviewer.exe --unregister`. Danach in den Standard-Apps wieder die gewünschte App wählen.

## Logo und Oberfläche

- Das Logo zeigt eine Landschaft mit Sonne und Bergen in einem hellen Rahmen, in Türkis und Grün. Es ist programmatisch gezeichnet (`src/icon_pixels.rs`) und wird verwendet als:
  - Fenstersymbol,
  - in die exe eingebettetes Symbol (`build.rs` erzeugt eine ICO mit 16–256 px, eingebunden über `embed-resource`),
  - `DefaultIcon` der ProgID `fotoViewer.Bild`. Dateien, die mit fotoViewer verknüpft sind und kein eigenes Vorschaubild haben, zeigen dieses Logo.
- Dunkles, ruhiges Theme (`src/theme.rs`): fast schwarzer Bildhintergrund, Knöpfe ohne Rahmen, Akzent Türkis. Im Vollbild (F11) sind alle Leisten ausgeblendet.
- Bewertungen aus XMP-Sidecars (Sterne, Pick/Abgelehnt, „zu löschen“) liest fotoViewer nur, über `fotocore::xmp` wie fotoLib.

## Diagnose

- `FOTOVIEWER_TIMING=<datei>` schreibt die Startzeiten (Fenster, Vorschau, volles Bild) in die angegebene Datei.
- `FOTOVIEWER_BENCH=<ordner> cargo test --release -p fotoviewer bench -- --ignored --nocapture` misst die Dekodierzeiten.
