# fotoLib – XMP-Format und Kompatibilität

Recherche Stand 2026-12 (Lightroom Classic 13+/14, digiKam 8.x, DxO PhotoLab 9, LightCraft 0.22).
**[Q]** = durch Quelle belegt, **[F]** = Forenberichte, **[A]** = Annahme/Ableitung,
**[T]** = selbst getestet (LightCraft: `lightcraft-cli` mit eigener Test-Library).

| Aspekt | Lightroom Classic | digiKam 8 | DxO PhotoLab 9 | LightCraft 0.22 |
|---|---|---|---|---|
| Sidecar-Name | `DSCF0001.xmp` [A, Adobe-Standard] | Standard `DSCF0001.RAF.xmp`; mit *Einstellungen › Metadaten › Sidecars › „kompatibel mit kommerziellen Programmen“* `DSCF0001.xmp`. digiKam 8 liest nur die eingestellte Form [Q: docs.digikam.org, Bug 469248] | `DSCF0001.xmp` für RAW; eigene Daten in `.dop` [F: forum.dxo.com/t/53811] | Standard `DSCF0001.xmp` (*XMP-Einstellungen › naming: stem*); für ein JPG neben einem RAW `DSCF0001.JPG.xmp` [T] |
| Sterne | `xmp:Rating` 0–5 | `xmp:Rating` [Q: dmetadatasettingscontainer.cpp] | `xmp:Rating` (seit PL5) [Q: support.dxo.com 6640759778333] | `xmp:Rating` (schreibt es als Element in ein eigenes zweites `rdf:Description`) [T] |
| `xmp:Rating = -1` | nicht genutzt [F] | **ignoriert** [Q: Bug 367896] | zeigt **5 Sterne** [F: forum.dxo.com/t/35353] | – |
| Pick/Reject | seit LrC 13.2 `xmpDM:pick` (1/-1/0) + `xmpDM:good` [Q: Adobe-Community „LrC v13.2 and flags in XMP“] | `digiKam:PickLabel` 0/1 Reject/2 offen/3 Pick; liest auch `xmpDM:pick` [Q: dmetadata_labels.cpp] | nicht über XMP (nur `.dop`/Datenbank) [F] | **nur `lc:flag`** = `pick`/`reject`/`none` (Namensraum `http://ns.lightcraft.app/lc/1.0/`); `xmpDM:pick` und `digiKam:PickLabel` werden ignoriert und beim Speichern unverändert stehen gelassen [T] |
| Stichwörter | `dc:subject`, `lr:hierarchicalSubject` | `digiKam:TagsList`, `dc:subject`, `lr:hierarchicalSubject` | `dc:subject` | `dc:subject` [T] |
| JPG | nur eingebettetes XMP (außer als Begleit-JPG eines RAF) [F] | Sidecar, wenn „aus Sidecar lesen“ an [Q] | eingebettet [F] | eigenes Foto: liest `DSCF0001.JPG.xmp` oder eingebettetes XMP, neben einem RAW **nicht** `DSCF0001.xmp` [T] |
| RAF+JPG | Standard („JPG neben RAW als separate Fotos“ **aus**): JPG gehört zum RAF, gemeinsames `DSCF0001.xmp` [Q/F] | gemeinsames `DSCF0001.xmp` [A] | getrennt [F] | getrennte Fotos [T] |
| Externe Änderung | *Metadaten › Metadaten aus Dateien lesen* bzw. Hinweis-Symbol [Q/F] | *Metadaten neu einlesen* [A] | mit „Immer synchronisieren“ automatisch [Q] | *Metadaten aus Datei lesen* (`photo.readMetadataFromFile`) wirkt immer; *Ordner synchronisieren* meldet die Änderung erst, wenn die Sidecar > 1 h nach Import/letzter Bearbeitung in LightCraft gespeichert wurde (Zeitzonenfehler bei UTC+1) [T] |

## Was fotoLib schreibt

Eine gemeinsame Datei **`<stem>.xmp`** pro Aufnahme (RAF + JPG + HIF), wie die ~5100 vorhandenen
Sidecars im Katalog. Vorhandene `<stem>.<ext>.xmp` (z. B. von darktable) werden mitgepflegt. Neu
angelegt wird nur `<stem>.<RAW>.xmp`, wenn neben dem RAW ein JPG/HIF liegt – für Greycard (siehe
unten; Einstellung „Sidecar auch als <Bild>.RAF.xmp (Greycard)“, `greycard_xmp`, Standard an).

| fotoLib | Felder |
|---|---|---|
| 0–5 Sterne | `xmp:Rating` |
| Pick (P/Z) | `digiKam:PickLabel="3"`, `xmpDM:pick="1"`, `xmpDM:good="True"`, `lc:flag="pick"` |
| Reject (X) | `digiKam:PickLabel="1"`, `xmpDM:pick="-1"`, `xmpDM:good="False"`, `lc:flag="reject"` – bewusst **kein** `xmp:Rating=-1` |
| Flag entfernen (U) | `digiKam:PickLabel="0"`, `xmpDM:pick="0"`, `xmpDM:good` entfernt, `lc:flag="none"`, `greycard:Flag` entfernt |
| Pick/Reject zusätzlich | `greycard:Flag="pick"`/`"reject"` (Namensraum `https://greycard.org/ns/1.0/`) |
| Merker | `fotoRating:flag` = zuletzt geschriebenes Flag (`http://ns.fotosync.app/fotorating/1.0/`) |
| zu löschen (D) | Stichwort `toDelete` in `dc:subject`, `digiKam:TagsList`, `lr:hierarchicalSubject` |
| Farbe (6–9, Menü) | `xmp:Label` = `Red`/`Yellow`/`Green`/`Blue`/`Purple` (Lightroom-Standardnamen) und `digiKam:ColorLabel` = 1/3/4/5/6; „keine“ entfernt beide. Nur geschrieben, wenn die Farbe geändert wird – sonst bleibt eine vorhandene Farbe unberührt. Gelesen: `xmp:Label` (auch deutsche Namen), sonst `digiKam:ColorLabel` |
| NSFW (Menü) | Stichwort `nsfw` in `dc:subject` (und in `digiKam:TagsList`/`lr:hierarchicalSubject`, falls vorhanden) |
| jede Änderung | `xmp:MetadataDate` = jetzt |

Gelesen wird zusätzlich `xmp:Rating=-1` (darktable, Greycard) als Reject. Jedes Programm ändert nur
sein eigenes Flag-Feld und lässt die anderen veraltet stehen. Steht der Merker `fotoRating:flag` in
der Datei, gilt das erste Feld (`lc:flag`, `greycard:Flag` – auch sein Fehlen –, `digiKam:PickLabel`,
`xmpDM:pick`, `xmp:Rating<0`), das vom Merker abweicht; sonst der Merker. Ohne Merker (ältere
Dateien): `greycard:Flag`, dann `lc:flag`, dann `digiKam:PickLabel`, dann `xmpDM:pick`. Gibt es mehrere Sidecars einer Aufnahme (`<stem>.xmp`,
`<stem>.JPG.xmp` …), liest fotoLib die zuletzt gespeicherte.

**Zusammenführen statt überschreiben:** Die Datei wird als XML-Ereignisstrom durchgereicht; nur die
Felder oben werden ersetzt (an ihrer Stelle bzw. am Ende des ersten `rdf:Description`). Alle anderen
Attribute, Einrückungen, Stichwörter, Lightroom-`crs:`-Einstellungen, darktable-Historien usw. bleiben
byte-genau erhalten. Geprüft gegen alle 5161 Sidecars in `D:\Fotos\Fuji XT5\Catalog` (nur im Speicher,
`cargo run --release -p fotocore --example xmp_check -- <ordner>`): 5161 × hin und zurück fehlerfrei.
Geschrieben wird atomar (temporäre Datei + Umbenennen).

**Optional (Einstellungen › „Bewertung zusätzlich in JPGs einbetten“, Standard aus):** dasselbe
XMP wird in das APP1-XMP-Segment der Kamera-JPGs geschrieben (Bilddaten bleiben unverändert). HEIF wird
nicht eingebettet.

## Hinweise für die Programme

* **digiKam:** „Sidecar-Dateinamen kompatibel mit kommerziellen Programmen“ und „aus Sidecar lesen“
  einschalten, danach *Metadaten aus Dateien neu einlesen*.
* **Lightroom Classic:** Nach dem Bewerten in fotoLib *Metadaten › Metadaten aus Dateien lesen*.
  Flags werden erst ab LrC 13.2 aus XMP übernommen.
* **LightCraft:** Das RAF zeigt Sterne, Pick/Reject und `toDelete` aus `<stem>.xmp` direkt beim
  Import. Nach dem Bewerten in fotoLib die Fotos markieren und *Metadaten aus Datei lesen*
  wählen. Das JPG neben dem RAF ist in LightCraft ein eigenes Foto: Es übernimmt die Bewertung nur
  mit der Einstellung „Bewertung zusätzlich in JPGs einbetten“ oder wenn LightCraft schon ein
  `<stem>.JPG.xmp` angelegt hat (fotoLib pflegt es dann mit).
* **DxO PhotoLab 9:** Sterne werden gelesen („Immer synchronisieren“), Pick/Reject nicht – DxO speichert
  diese nur in `.dop`. Das Stichwort `toDelete` ist als Schlüsselwort sichtbar.

## Fokuspunkt

Fujifilm-MakerNote `0x1023 FocusPixel` (int16u[2], exiftool). Koordinaten im ungedrehten Sensorbild
in voller Auflösung (X-T5: 7728×5152). Geprüft an 40 Aufnahmen: Das 1/20-Messfeld am Fokuspunkt
erreicht im Median 90 % (min. 81 %) der Schärfe des schärfsten von 96 Bildfeldern.

## Greycard

Recherche 2026-12-07 im Quelltext von Greycard (Rust/Slint, GPL-3.0,
<https://github.com/jessolmstead/greycard>, Spiegel <https://sourceforge.net/mirror/greycard/>):
`crates/greycard-edit-io/src/xmp.rs`, `crates/greycard-edit/src/{meta,sidecar,xmp}.rs`,
`crates/greycard-core/src/exif.rs`, `docs/guide/library.md`, `docs/guide/import.md`.

* **Eigene Sidecar `.gcd`** (JSON): `IMG.RAF.gcd` neben dem Bild oder `.greycard/IMG.RAF.gcd`.
  `meta` = `rating` 0–5, `flag` none/pick/reject, `label` none/red/yellow/green/blue/purple,
  `keywords`, `title`, `caption`. fotoSync **liest** sie (`fotocore::greycard`): Ist sie die neueste
  Quelle der Aufnahme, kommen Sterne, Pick/Reject, `toDelete` und Stichwörter in die Library.
  Geschrieben wird sie nie. Beim Löschen einer Aufnahme wandert sie mit in den Papierkorb.
* **XMP**: Greycard liest XMP immer (Bewertungen schreibt es nur mit „Write XMP sidecars“). Gelesen
  werden `xmp:Rating` (-1 = Reject), `xmp:Label` (Farbname, Groß-/Kleinschreibung egal),
  `greycard:Flag`, `dc:subject`, `lr:hierarchicalSubject`, `dc:title`/`dc:description`, Ort
  (`photoshop:City` …), `tiff:Orientation`, `greycard:TimeShift`, Attribut- und Elementform. Keine
  MWG-Gesichtsregionen. Unbekannte Felder lässt Greycard beim Schreiben unverändert. Ändert sich
  die XMP (Hash), übernimmt Greycard sie beim nächsten Öffnen/Indexieren.
* **Dateiname**: `IMG.RAF.xmp` ist immer die eigene Datei des RAW. `IMG.xmp` gilt nur als eigene,
  wenn kein anderes Bild den Stamm teilt. Bei RAF + JPG liest Greycard sie nur, wenn sie
  ausschließlich Sterne/Farbe enthält (wie bei FastRawViewer oder Photo Mechanic). Unsere `IMG.xmp`
  (mit `digiKam:`/`xmpDM:`/`lc:`) ignoriert es dort, daher legt fotoLib `IMG.RAF.xmp` an.
* **Library**: Greycard hat eine eigene SQLite (`greycard/library.sqlite`, nur ein wiederaufbaubarer
  Index; maßgeblich sind die Ordner). Es importiert Lightroom-Classic-Kataloge (`.lrcat`, 15.2–16.0).
  Fremde Datenbanken wie die von fotoSync liest es nicht, deshalb geht der Austausch nur über die
  Sidecars.
