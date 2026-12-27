# Changelog

All notable changes to fotoBench. The section of each version is published as the
release notes on GitHub (and shown by the built-in updater), so keep entries short and
written for users.

## [Unreleased]

## [0.1.14] - 2026-12-28

### New
- fotoViewer: **open in new window** – right-click, middle-click or `Ctrl+Enter` in the gallery opens the image or video in another fotoViewer window; also from the single view.
- fotoViewer: **minimal view** (`Ctrl+M`) shows only the image, without toolbars and window frame. Drag the image to move the window, drag the edges to resize it; `Ctrl+M` or `Esc` brings everything back.
- fotoViewer: **always on top** (`Ctrl+T`) keeps the window above all other windows. Both are also in the right-click menu, under Settings and in the MCP tool `set_window`.
- fotoLib: new filter **File format** in the search bar: find shots where the RAW, JPG or HEIF file is present or missing, e.g. all RAW files without a JPG. Also in dynamic albums and the MCP tool `search_photos` (`has_raw`, `has_jpg`, `has_heif`).

## [0.1.13] - 2026-12-25

### Changed
- Editing (crop, straighten, rotate, flip) in fotoLib and fotoViewer: three ways to save – **Save** replaces the original (the old version goes to the recycle bin first; a warning on drives without one), **Save as copy**, and **Save as …** with a choice of folder, name and format.
- fotoLib single view: with people hidden (`N`), hovering a face still shows its frame, and a face **without a name** can be clicked and assigned right away.

### New
- fotoLib: the sections of the **info panel** (keywords, shot, Fuji look, quality, file, people) can be moved up and down with the arrows in their headings or by right-click, collapsed by clicking the heading, and each detail or whole section can be switched on or off (right-click, or **Customize view …** at the bottom); everything is remembered.
- fotoLib: **Fuji looks**. For photos from Fujifilm cameras the info panel shows the film simulation and all image settings, recognizes the look (“similar to …” if something was changed; clarity and D range priority do not make it a different look) and lets you name it. New filters **Fuji look** and **Film simulation**; the MCP tool `get_photo` reports the look too.
- fotoLib and fotoSync: the name of a recognized Fuji look can be written as a **keyword** (`fuji_<name>`) into the XMP sidecars, for existing and new photos. Off by default (Settings → **Fuji look as keyword**); the number of affected photos is shown first. Renaming a look replaces only keywords set automatically; image files are never changed.
- **fujiSims**, a new small program (View menu in fotoLib): a collection of Fuji looks shared with fotoLib, grouped by film simulation. Paste a recipe copied from a web page such as fujirecipes.co, edit all settings, read the profiles C1–C7 from the camera over USB (new named looks are added to the collection, existing ones are always kept) and write looks back – with a comparison, an automatic backup of the slot and a check afterwards. The camera connection is Windows only and **experimental**: it relies on undocumented commands; reading has been tried on an X-T6, writing not on any camera yet.
- fotoSync: **eject the SD card** from the final window after a sync. Can be set to happen automatically per card (Settings → SD cards, or when a new card is first inserted); the final window then announces it and lets you skip it once. Never automatic when the sync had problems.
- Repair window: a third tab **Rotate & crop** turns, straightens or crops the repaired photo (e.g. to cut away an edge that could not be repaired), and stars and flags (pick, reject, to delete) can be set right in the window. Saving uses separate buttons **Replace original** and **Save as copy** instead of a choice above them. With several photos, all are searched in parallel in the background and the next one is prepared while you look at the current one.
- fotoLib and fotoViewer: **Repair damaged image** (right-click › Edit). Fixes photos where the rest of the image is shifted sideways with a colour cast from some point on (missing bytes after data recovery or a failing disk). JPEGs are repaired losslessly in the image data, other files on their pixels. Several breaks per photo are found, also in photos with large plain areas such as a wall or a sofa, and the garbled stripe left at each break is smoothed away (single damaged blocks are checked one by one and filled with a vertical blend instead of a mix of the blocks above and below).
- fotoLib and fotoViewer: repairing opens a **repair window** with the result. *Standard* shows the automatic repair, *Advanced* lets you adjust each break by hand (shift with arrow keys, start, row, colour cast via sliders or by clicking a spot above and below the break; add or remove breaks). Several photos: all get the standard repair and you step through them one by one. Hold the mouse button on the image to hide the break marks. Shift, start and row have sliders with a typeable value, and a break can be set again by clicking into the image. RAW files (e.g. NEF): the damaged embedded JPEG is repaired losslessly and saved as a JPEG copy with the RAW file’s EXIF data.
- fotoLib: repairs show up in the **Activity** tab and can be undone (the old version is kept for 90 days).
- fotoLib: **Recompute image quality** also re-reads the files and rebuilds their thumbnails.
- fotoLib: **Edit in the gallery** (right-click › Edit in grid view): rotate, flip and repair all selected photos at once – replace the originals (old versions to the recycle bin) or save copies, with progress and cancel.
- fotoLib: new **Activity** tab with the history of all changes – ratings, colors, keywords, face assignments, persons, albums and moved shots – with thumbnails (click opens the photo or album), time and an **Undo** button per entry. **Ctrl+Z** undoes the last change. Changes made by an AI assistant are listed too (MCP tool `list_activity`).

### Fixed
- Links to web pages (help window, update window, release page) did nothing when clicked in any of the programs.
- Copy and paste between the programs and other applications did not work (Ctrl+C / Ctrl+V, “Copy path”): text stayed inside the program.
- fotoLib info panel: with several photos selected, long keyword chips (e.g. “#… (3/12)”) and long suggestions no longer widen the panel and shift the layout; they are shortened instead (full name in the tooltip).

## [0.1.12] - 2026-12-20

### Changed
- Marking a shot **to delete** (`D`) now always **rejects** it too; a **pick** (or removing the reject) clears the delete mark again. Removing only the delete mark keeps the reject. Applies in fotoLib, fotoViewer and the MCP tools.

### New
- fotoLib: **crop, straighten the horizon, rotate and flip** in the single view (`K` or right-click › Edit), the same tools as in fotoViewer. The result is saved as a copy `<name>_bearbeitet` next to the original, which stays unchanged.
- fotoViewer videos: the **mouse wheel zooms into the video** (around the pointer, also `+`/`−`, drag to pan, `Ctrl+0` to fit), `Ctrl`+wheel browses like for photos.
- fotoLib videos: the mouse wheel and `+`/`−` **zoom into the video** too.
- Video frames: **Save frame to …** (context menu, right-click on the camera button) asks for the target folder.
- fotoViewer and fotoLib videos: **one frame forward** (`.` or the new button next to play) and **save the current frame as JPEG** (camera button, `Shift+S` in fotoViewer, right-click menu) at full resolution next to the video, with the video's capture time plus the position.

### Fixed
- fotoLib: with many keywords the keyword chips in the info column now wrap; before, the row ran past the edge and pushed the whole info column out of the window. The same for many conditions in the search bar.

## [0.1.11] - 2026-12-15

### New
- fotoLib **search by image content**: the text field of the search bar now also finds photos whose content matches the text, e.g. “dog on the beach” or “sunset” (English works best). Uses the stored AI embeddings; the text part of the model (223 MB) is downloaded with the first search. Text that is exactly a keyword or a person searches only for that. Also in the MCP tool `search_photos`.
- fotoLib search: with two or more people or keywords, a switch chooses **all** or **any of them** (e.g. Erika or Otto). Right-click a person or keyword to **exclude** it (“without …”), right-click a shooting-data condition such as camera or lens to **invert** it (“not …”). Also in the MCP tool `search_photos` (`persons_mode`, `exclude_persons`, `keywords_mode`, `exclude_keywords`, `not` in `filters`).

### Changed
- fotoLib search field: the search starts from three characters after a short typing pause, or immediately with Enter, instead of after every keystroke.
- fotoLib single view: **Esc leaves it right away**, even when zoomed (it used to reset the zoom first).

## [0.1.10] - 2026-12-15

### New
- fotoLib person **Best of**: clicking an empty month opens the gallery with all photos from that month; right-click on a month photo offers the same.
- fotoLib folder menu: **Turn off face recognition …** for a folder and its subfolders. Its faces disappear from the People view and the library as if it had never been scanned; already named faces can be kept in the sidecars or deleted from them. **Turn on face recognition** brings the folder back.

### Changed
- fotoViewer: the **mouse wheel now zooms** the image (smoothly, around the pointer); **Ctrl+mouse wheel switches images**. Videos still switch with the wheel alone.
- Face suggestions: if two faces in a photo match the same person best, only the more similar one is suggested; the other no longer gets its second-best person as a substitute (measured: that was right only about one time in five).

### Fixed
- fotoLib: the mouse wheel now scrolls the **filmstrip** also when the pointer is over a thumbnail (before only in the gaps), and scrolls the zoomed **timeline** of the search sideways without holding Shift.

## [0.1.9] - 2026-12-13

### New
- fotoLib: **Edit EXIF data …** (context menu of photos, a selection or a folder) replaces “Change capture year”: change only the year, set a date and time, or shift the time by days/hours/minutes; also camera make/model, lens, title, description, creator and copyright. Stored in the XMP sidecars, image files stay untouched; sorting, filters and reorganizing use the new values.
- MCP tool `set_exif` (fotoSync, fotoLib): change capture date (year, fixed or shifted), camera, lens, title, description, creator and copyright for photos or a whole folder – sidecars only.
- fotoLib: **move folders** by dragging them onto another folder in the folder tree (with confirmation; ratings, library and previews move along).
- fotoLib: **View → Group folders by subfolder** shows a folder's photos subfolder by subfolder with a divider each; all dividers (subfolder, day, month) can be **collapsed** with the arrow on the left (Ctrl+click or right-click: all).
- fotoLib folder menu: **New subfolder …** and **Delete folder …** (to the recycle bin, with confirmation).

### Changed
- fotoLib photo context menu: stars are now a **Rating** submenu showing the current rating; “Delete marked now” is no longer in it (use the button in the top bar).

## [0.1.8] - 2026-12-13

### New
- fotoLib People: **★ Best of** shows a timeline with the best photo of the person for every month (picks and stars first, then image quality, face size and pose); also available to AI assistants as the MCP tool `person_best_of`.
- fotoLib People: **sort a person's photos by capture date** (newest or oldest first) or by folder; the capture month is shown on each tile, the exact day in the tooltip.
- fotoLib search: the **date filter is a date picker** – choose a whole year, a month or a day (typing still works).
- fotoLib search: **Ctrl+mouse wheel zooms the timeline**; zoomed in it shows weeks instead of months, with month names and a scroll bar.
- fotoLib: **remove keyword suggestions** with the × next to them (typos, old keywords); the photos keep the keyword, “Bring back removed suggestions” restores them.
- fotoSync: **remove event suggestions** with the × next to them when asked for the event of a card.
- fotoLib: **View → Sort order** for “All photos”, search, albums and parent folders: newest first (new default) or oldest first; a folder at the lowest level stays in shooting order.
- fotoLib: **Change capture year …** in the context menu for photos taken with the wrong year set in the camera; only the year changes, stored in the XMP sidecar (image files stay untouched). Sorting, timeline, date filter and reorganizing into date folders use the corrected date.

### Changed
- fotoLib search: “+ Person” lists people **by number of photos** (most frequent first) with a small person picture and the count.
- fotoLib search: the **color filter is a drop-down** and takes less space in the search bar.

### Fixed
- Reorganize: a photo with a video of the same name (e.g. phone motion photos) was read as a video and sorted by its file date instead of the capture date; it could also land in the video folder.
- fotoLib: keyword suggestions when adding keywords no longer include keywords that only NSFW photos carry while “Hide NSFW” is on.

## [0.1.7] - 2026-12-13

### New
- fotoLib People: in the suggestions, Shift+arrow keys select several suggestions (Ctrl+arrow moves only the outline); P/A, X and S then act on all of them.
- **Nikon NEF/NRW and other camera RAWs** in all programs: Canon CR2/CR3, Sony ARW, Olympus/OM ORF, Panasonic RW2, Leica RWL, Pentax PEF, Samsung SRW, Hasselblad 3FR, Phase One IIQ and DNG get previews from the embedded JPEG (usually full resolution), capture date, camera, lens and exposure from their EXIF data, correct rotation, grouping with the JPG of the same name, and open in fotoViewer without the Windows Raw Image Extension. fotoSync copies all of these from the card (missing RAW extensions are added to existing settings once).
- fotoLib: **Nudity (AI) filter**: under “+ Scene (AI)” a new range shows how likely a photo contains nudity, to find photos for the NSFW marker faster. Computed from the stored AI feature vectors, so existing libraries get it within seconds; nothing is marked automatically.
- fotoLib Library statistics: new **“AI & faces”** tab – how many photos have a current AI rating, scene and nudity value, how many are measured for image quality, how many are searched for faces, and how many faces are named, suggested, unknown, below the limits or ignored. Also available to AI assistants as the MCP tool `analysis_stats`.
- fotoLib Library statistics: **click to search** – clicking a person, camera, lens, place, keyword, rating, scene or the nudity value opens the gallery with a matching search. The time span is now a **timeline with one bar per month**: click a month or drag across a span to filter by date. New lists of the most frequent lenses and keywords.
- fotoLib search: **timeline for the date filter** – the “Timeline” button (also opens when typing a date) shows photos per month; click a bar or drag a span to set the date filter.
- fotoLib Reorganize folder: **“Best resolution”** picks the version with the most pixels for every conflict (tie: RAW first, then the larger file; byte-identical duplicates keep the existing one), and **“Keep new”** now works for all conflicts at once. Rows can be **multi-selected** (Ctrl/Shift+click, Shift/Ctrl+↑/↓, Ctrl+A) and decided together with the buttons or the keys 1–4 and B.
- fotoLib Reorganize folder: clearer conflict rows – a decision bar with four equally wide fields (Keep existing · Keep new · Keep both · Skip), resolution in megapixels and a badge on the better version.

### Changed
- fotoLib Library statistics: more padding, bars adapt to the column width instead of touching the edge.
- fotoLib Reorganize folder: “Keep new” carries the existing shot's rating over (higher stars, pick before reject), keeps its sidecar if the new shot has none and, for duplicates, keeps formats only the existing shot has. It is unavailable where something unique would be lost.

### Fixed
- Dialogs no longer move when a click narrowly misses a checkbox or button; they are moved by the handle at the top edge.

## [0.1.6] - 2026-12-13

### New
- fotoLib People: the “Assign” panel shows the whole photo with the selected face framed and how large the face is.
- fotoLib People: “What counts as a face …” hides tiny background faces and uncertain detections from “Unknown” and the suggestions (minimum size, recommended 3 %, and minimum confidence; reversible, shared by all programs). “View hidden” shows the faces a setting would drop with their size and confidence (values below the limit in red), and “Show anyway” keeps single faces despite the limits.
- fotoLib: View → “Mark unknown faces” shows a person icon with the number of faces without a name in the icon row of gallery photos.
- fotoLib: a photo opened from People in the single view returns to People with Esc or Enter.
- fotoLib: G switches to the gallery from People and Duplicates too.
- fotoLib People: person choices show the person's folder, duplicate names appear as "Name · Folder"; "Merge" uses a search field with an alphabetical list instead of a drop-down.
- fotoLib People suggestions: P accepts (besides A/Enter), S opens “Other person” with the name field focused (type or pick with ↑/↓), the right panel shows the photo of the current suggestion, and after ✔/✖ by mouse the next suggestion is current.
- fotoLib: "Open in" submenu in the context menu – Explorer, fotoViewer and other photo
  programs. Settings → Programs finds DxO PhotoLab, greycard, LightCraft, PhotoCraft,
  Lightroom Classic, Photoshop, Affinity Photo, Capture One, ON1 Photo RAW, darktable,
  RawTherapee and GIMP on its own (path editable), plus any custom program with its own
  arguments; optionally passes the RAW file.
- More naming placeholders: `{camera}`, `{focal}`, `{focal35}`, `{aperture}`,
  `{shutter}`, `{ev}`, `{program}` from EXIF, plus `{num}` (image number), `{folder}`
  (current folder) and `{fdate:…}` (file modification date).
- fotoLib gallery: Ctrl+arrow key moves on and adds that photo to the selection.
- fotoLib compare: with images in several rows, Up/Down jumps between the rows;
  Shift/Ctrl+Up/Down swaps the active image for the previous/next one.
- fotoLib single view and compare: a filmstrip below the image shows the previous and
  next photos with the current one in the middle; click to jump (in compare: replace the
  active image, Ctrl+click adds it). Toggle with B or View → Filmstrip.
- "Remove from original name" in the introduction, and everywhere it appears each
  pattern is explained, with an example and a "Restore default" button.

### Changed
- fotoLib faces: a person is suggested at most once per photo and never for a second face
  on a photo where they are already confirmed; the other face gets its next-best person.
- fotoLib compare: the first image is always active when compare opens.
- fotoLib single view: Shift+arrow selects images (shown in the filmstrip), C then compares
  them; Page Up/Down zoom in/out one step.
- fotoLib compare: Shift+Left/Right add/remove images like Ctrl+Left/Right.
- fotoLib: with auto-advance on, pick and reject in compare now move on to the next
  compared image.
- fotoLib filter bar: instead of one long "+ Photo data" menu, each group has its own
  button: Shooting data, Image quality, Sharpness, Exposure & noise, Series, Subject,
  Scene (AI).
- The placeholder overview is now a table grouped by date, file, camera and sync,
  with an example value for each placeholder (fotoSync and fotoLib re-sort).
- The fotoSync settings window is wider, so long destination folders fit.

### Fixed
- fotoLib gallery: Shift+arrow keys (and Shift+Home/End/Page) now select everything up to
  the target photo; the Shift key was ignored before. Shift+C works again too.
- fotoLib gallery: Ctrl+A selects all photos instead of toggling auto-advance.
- fotoLib compare: the info panel and status bar follow the active image.
- fotoLib: the I key now toggles the info panel, as documented (it did nothing).
- fotoSync settings: the name field of known SD cards is wide enough again (it shrank to a
  few characters), and a backup's settings panel no longer has a large empty area.

## [0.1.5] - 2026-12-12

### New
- Introduction on first start of fotoLib and fotoSync: a short overview of the three
  programs, then step by step the first sync (catalog folder, naming scheme), the first
  backup (target drive) and the first library folder. Every step can be skipped; open it
  again from the help (fotoLib: “?” → “Show introduction again”, fotoSync: tray menu
  “Introduction …”).
- Placeholder picker for naming schemes: typing `{` in a folder or file name field (fotoSync
  settings, “Unknown SD card”, re-sorting in fotoLib) lists all placeholders with a short
  explanation; an assistant helps with date formats (with preview) and optional parts like
  `[_{event}]`.
- Test mode “like a first start”: `--fresh` (or `FOTOBENCH_FRESH=1`) starts fotoLib, fotoSync
  and fotoViewer with a separate, fresh data folder under `%LOCALAPPDATA%\fotoSync-test`. Real
  data and settings stay untouched, no MCP servers, no updates, SD cards only when allowed.
  A bar shows “TEST MODE” and can reset the test folder. Script `fotoBench-Testmodus.ps1` and
  an optional Start menu folder from the installer.
- New help window in all three programs with tabs for keyboard shortcuts, the manual
  (shown right in the window, chapters on the left) and versions and updates.
- Versions and updates: installed version, every version with its release notes, and an
  “Update to …” button to install a specific newer version.
- fotoSync settings: choose how many syncs and backup runs stay in the history, and after
  how many days old log lines are deleted (default 30).

### Changed
- fotoSync tray menu: “Check and rename folders” removed (use Reorganize in fotoLib);
  “Sync inserted card now” is only available while a card is inserted.
- fotoSync settings window is taller, and the sync and backup history tables scroll on
  their own with a fixed header.
- Log lines now carry the date.

### Fixed
- fotoViewer: the language could not be changed in the Settings menu.
- Help in fotoSync and fotoViewer opened only a folder instead of the page (English UI).
- Arrows and symbols were missing in fotoSync and fotoViewer.

## [0.1.4] - 2026-12-12

### New
- fotoLib checks for updates when it opens and shows a new version in a window with its
  release notes, with “Install now” (starts fotoSync if needed) and “Later”.
- fotoSync shows a notification right at start when a newer version is already known.

### Fixed
- Updates: fotoSync now also checks for a new version shortly after every start, not only
  once every 24 hours, so a fresh release shows up right away.

## [0.1.3] - 2026-12-12

### New
- Search filters: the image quality values under **+ Photo data** are now split into
  four sections – Image quality, Sharpness, Exposure & noise and Series.

## [0.1.2] - 2026-12-12

### Changed
- Version bump only, to test the built-in updater.

## [0.1.1] - 2026-12-12

### Changed
- Releases are now titled “fotoBench”.

## [0.1.0] - 2026-12-12

First public release.

### New
- **fotoSync**: imports SD cards into the photo catalog (BLAKE3-verified before anything
  is deleted from the card), backs up the catalog to external drives, reorganizes folders.
- **fotoLib**: browse, compare and rate photos, albums (static and dynamic), people
  (face recognition), duplicates, image quality and AI rating, scene detection,
  filters by shooting data, quality, subject and scene.
- **fotoViewer**: fast image viewer with rating, crop, rotate, flip and print.
- User interface and help in German and English, with a language setting.
- Built-in updater for installs from GitHub releases.

### Known limitations
- GPU acceleration (DirectML) is Windows-only; macOS and Linux run AI features on the CPU.
- No package for Intel Macs; Linux needs glibc 2.38 or newer.
